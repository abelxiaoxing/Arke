use std::{
    fs::File,
    io::{ErrorKind, Write},
    os::fd::{AsRawFd, BorrowedFd, OwnedFd},
};

use calloop::{LoopHandle, PostAction};
use filedescriptor::Pipe;
use strum::IntoEnumIterator;
use wayland_client::{Connection, protocol::wl_data_offer::WlDataOffer};
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1;

use crate::linux::platform::{PIPE_READ_TIMEOUT, read_fd_with_timeout};
use gpui::{ClipboardEntry, ClipboardItem, Image, ImageFormat, hash};

/// Text mime types that we'll offer to other programs.
pub(crate) const TEXT_MIME_TYPES: [&str; 3] =
    ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
pub(crate) const FILE_LIST_MIME_TYPE: &str = "text/uri-list";

/// Text mime types that we'll accept from other programs.
pub(crate) const ALLOWED_TEXT_MIME_TYPES: [&str; 2] = ["text/plain;charset=utf-8", "UTF8_STRING"];

pub(crate) struct Clipboard {
    connection: Connection,
    loop_handle: LoopHandle<'static, ()>,
    self_mime: String,

    // Internal clipboard
    contents: Option<std::sync::Arc<ClipboardItem>>,
    generation: u32,
    formats: Vec<String>,
    listener: Option<gpui::ClipboardOfferListener>,
    owned: bool,
    primary_contents: Option<ClipboardItem>,

    // External clipboard
    cached_read: Option<ClipboardItem>,
    current_offer: Option<DataOffer<WlDataOffer>>,
    cached_primary_read: Option<ClipboardItem>,
    current_primary_offer: Option<DataOffer<ZwpPrimarySelectionOfferV1>>,
}

pub(crate) trait ReceiveData {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>);
}

impl ReceiveData for WlDataOffer {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>) {
        self.receive(mime_type, fd);
    }
}

impl ReceiveData for ZwpPrimarySelectionOfferV1 {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>) {
        self.receive(mime_type, fd);
    }
}

#[derive(Clone, Debug)]
/// Wrapper for `WlDataOffer` and `ZwpPrimarySelectionOfferV1`, used to help track mime types.
pub(crate) struct DataOffer<T: ReceiveData> {
    pub inner: T,
    mime_types: Vec<String>,
}

impl<T: ReceiveData> DataOffer<T> {
    pub fn new(offer: T) -> Self {
        Self {
            inner: offer,
            mime_types: Vec::new(),
        }
    }

    pub fn add_mime_type(&mut self, mime_type: String) {
        self.mime_types.push(mime_type)
    }

    pub(super) fn has_mime_type(&self, mime_type: &str) -> bool {
        self.mime_types.iter().any(|t| t == mime_type)
    }

    fn read_bytes(&self, connection: &Connection, mime_type: &str) -> Option<Vec<u8>> {
        let pipe = Pipe::new().unwrap();
        self.inner.receive_data(mime_type.to_string(), unsafe {
            BorrowedFd::borrow_raw(pipe.write.as_raw_fd())
        });
        let fd = pipe.read;
        drop(pipe.write);

        connection.flush().unwrap();

        match read_fd_with_timeout(fd, PIPE_READ_TIMEOUT) {
            Ok(bytes) => Some(bytes),
            Err(err) => {
                log::error!("error reading clipboard pipe: {err:?}");
                None
            }
        }
    }

    fn read_text(&self, connection: &Connection) -> Option<ClipboardItem> {
        let mime_type = self.mime_types.iter().find(|&mime_type| {
            ALLOWED_TEXT_MIME_TYPES
                .iter()
                .any(|&allowed| allowed == mime_type)
        })?;
        let bytes = self.read_bytes(connection, mime_type)?;
        let text_content = match String::from_utf8(bytes) {
            Ok(content) => content,
            Err(e) => {
                log::error!("Failed to convert clipboard content to UTF-8: {}", e);
                return None;
            }
        };

        // Normalize the text to unix line endings, otherwise
        // copying from eg: firefox inserts a lot of blank
        // lines, and that is super annoying.
        let result = text_content.replace("\r\n", "\n");
        Some(ClipboardItem::new_string(result))
    }

    fn read_image(&self, connection: &Connection) -> Option<ClipboardItem> {
        for format in ImageFormat::iter() {
            let mime_type = format.mime_type();
            if !self.has_mime_type(mime_type) {
                continue;
            }

            if let Some(bytes) = self.read_bytes(connection, mime_type) {
                let id = hash(&bytes);
                return Some(ClipboardItem {
                    entries: vec![ClipboardEntry::Image(Image { format, bytes, id })],
                });
            }
        }
        None
    }
}

impl Clipboard {
    pub fn new(connection: Connection, loop_handle: LoopHandle<'static, ()>) -> Self {
        Self {
            connection,
            loop_handle,
            self_mime: format!("pid/{}", std::process::id()),

            contents: None,
            generation: 0,
            formats: Vec::new(),
            listener: None,
            owned: false,
            primary_contents: None,

            cached_read: None,
            current_offer: None,
            cached_primary_read: None,
            current_primary_offer: None,
        }
    }

    pub fn observe(&mut self, listener: gpui::ClipboardOfferListener) {
        listener(self.generation, &self.formats);
        self.listener = Some(listener);
    }

    pub fn set(&mut self, item: std::sync::Arc<ClipboardItem>, formats: Vec<String>) -> u32 {
        self.owned = true;
        self.contents = Some(item);
        self.replace_offer(None);
        self.cached_read = None;
        self.changed(formats);
        self.generation
    }

    fn changed(&mut self, formats: Vec<String>) {
        self.generation = self.generation.wrapping_add(1);
        self.formats = formats;
        if let Some(listener) = &self.listener {
            listener(self.generation, &self.formats);
        }
    }

    pub fn owns(&self, generation: u32) -> bool {
        self.owned && self.generation == generation
    }

    pub fn selection_marker(&self) -> String {
        format!("{}/{}", self.self_mime, self.generation)
    }

    pub fn read_mime(
        &self,
        types: &[&str],
        executor: &gpui::BackgroundExecutor,
    ) -> Option<(u32, gpui::Task<anyhow::Result<Vec<u8>>>)> {
        let mime = types
            .iter()
            .copied()
            .find(|ty| self.formats.iter().any(|f| f == ty))?;
        let task = if self.owned {
            let data = bytes_for(self.contents.as_ref()?, mime)?;
            gpui::Task::ready(Ok(data))
        } else {
            let pipe = Pipe::new().ok()?;
            let offer = self.current_offer.as_ref()?;
            offer.inner.receive_data(mime.to_owned(), unsafe {
                BorrowedFd::borrow_raw(pipe.write.as_raw_fd())
            });
            drop(pipe.write);
            let result = self.connection.flush();
            executor.spawn(async move {
                result?;
                read_fd_with_timeout(pipe.read, PIPE_READ_TIMEOUT)
            })
        };
        Some((self.generation, task))
    }

    pub fn set_primary(&mut self, item: ClipboardItem) {
        self.primary_contents = Some(item);
    }

    pub fn set_offer(&mut self, data_offer: Option<DataOffer<WlDataOffer>>) {
        if self.owned
            && data_offer
                .as_ref()
                .is_none_or(|offer| offer.has_mime_type(&self.selection_marker()))
        {
            // Selection offers follow keyboard focus. Losing focus does not take our source's
            // ownership away; only its Cancelled event (or another client's offer) does.
            if let Some(offer) = data_offer {
                offer.inner.destroy();
            }
            self.cached_read = None;
            return;
        }
        self.owned = false;
        self.contents = None;
        self.cached_read = None;
        let formats = data_offer
            .as_ref()
            .map_or_else(Vec::new, |offer| offer.mime_types.clone());
        self.replace_offer(data_offer);
        self.changed(formats);
    }

    fn replace_offer(&mut self, next: Option<DataOffer<WlDataOffer>>) {
        if let Some(old) = std::mem::replace(&mut self.current_offer, next) {
            old.inner.destroy();
        }
    }

    /// Ends our ownership when the compositor cancels this generation's source.
    pub fn cancel(&mut self, generation: u32) {
        if self.owns(generation) {
            self.release();
        }
    }

    /// Ends our ownership and stops advertising the representations immediately.
    pub fn release(&mut self) {
        self.owned = false;
        self.contents = None;
        self.cached_read = None;
        self.replace_offer(None);
        self.changed(Vec::new());
    }

    pub fn set_primary_offer(&mut self, data_offer: Option<DataOffer<ZwpPrimarySelectionOfferV1>>) {
        self.cached_primary_read = None;
        self.current_primary_offer = data_offer;
    }

    pub fn self_mime(&self) -> String {
        self.self_mime.clone()
    }

    pub fn send_primary(&self, _mime_type: String, fd: OwnedFd) {
        if let Some(text) = self
            .primary_contents
            .as_ref()
            .and_then(|contents| contents.text())
        {
            self.send_bytes(fd, text.as_bytes().to_owned());
        }
    }

    pub fn read(&mut self) -> Option<ClipboardItem> {
        if self.owned {
            return self.contents.as_deref().cloned();
        }
        let offer = self.current_offer.as_ref()?;
        if let Some(cached) = self.cached_read.clone() {
            return Some(cached);
        }

        let item = offer
            .read_text(&self.connection)
            .or_else(|| offer.read_image(&self.connection))?;

        self.cached_read = Some(item.clone());
        Some(item)
    }

    pub fn read_primary(&mut self) -> Option<ClipboardItem> {
        let offer = self.current_primary_offer.as_ref()?;
        if let Some(cached) = self.cached_primary_read.clone() {
            return Some(cached);
        }

        if offer.has_mime_type(&self.self_mime) {
            return self.primary_contents.clone();
        }

        let item = offer
            .read_text(&self.connection)
            .or_else(|| offer.read_image(&self.connection))?;

        self.cached_primary_read = Some(item.clone());
        Some(item)
    }

    pub fn send_bytes(&self, fd: OwnedFd, bytes: Vec<u8>) {
        let mut written = 0;
        self.loop_handle
            .insert_source(
                calloop::generic::Generic::new(
                    File::from(fd),
                    calloop::Interest::WRITE,
                    calloop::Mode::Level,
                ),
                move |_, file, _| {
                    let file = unsafe { file.get_mut() };
                    loop {
                        match file.write(&bytes[written..]) {
                            Ok(n) if written + n == bytes.len() => {
                                written += n;
                                break Ok(PostAction::Remove);
                            }
                            Ok(n) => written += n,
                            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                                break Ok(PostAction::Continue);
                            }
                            Err(_) => break Ok(PostAction::Remove),
                        }
                    }
                },
            )
            .unwrap();
    }
}

pub(super) fn bytes_for(item: &ClipboardItem, mime: &str) -> Option<Vec<u8>> {
    item.entries
        .iter()
        .find_map(|entry| match entry {
            ClipboardEntry::Mime { mime_type, bytes } if mime_type == mime => Some(bytes.clone()),
            _ => None,
        })
        .or_else(|| {
            TEXT_MIME_TYPES
                .contains(&mime)
                .then(|| item.text())
                .flatten()
                .map(String::into_bytes)
        })
}
