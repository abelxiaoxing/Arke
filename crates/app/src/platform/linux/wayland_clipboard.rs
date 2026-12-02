//! File transfers use the focused seat of GPUI's Wayland connection. The shell's
//! worker threads wait for transfers. Rendering a paste command only reads the offer.
use std::io;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use arke_platform::linux::clipboard::{FILE_TYPES, file_list, parse};
use flume::Sender;
use gpui::{App, ClipboardEntry, ClipboardItem};

use crate::shell::ClipboardFiles;

type ReadReply = io::Result<Option<(ClipboardFiles, u32)>>;

enum Request {
    Set(ClipboardItem, Sender<io::Result<u32>>),
    Read(Sender<ReadReply>),
    Clear(u32),
}

pub(super) struct Clipboard {
    requests: Sender<Request>,
    generation: AtomicU32,
    files: AtomicBool,
}

static CLIPBOARD: OnceLock<Clipboard> = OnceLock::new();

pub(super) fn active() -> Option<&'static Clipboard> {
    CLIPBOARD.get()
}

pub(super) fn start(cx: &App) {
    let Some(native) = cx.mime_clipboard() else {
        return;
    };
    let (requests, rx) = flume::unbounded();
    if CLIPBOARD
        .set(Clipboard {
            requests,
            generation: AtomicU32::new(0),
            files: AtomicBool::new(false),
        })
        .is_err()
    {
        return;
    }
    native.observe(Box::new(|generation, types| {
        if let Some(clipboard) = active() {
            clipboard.files.store(
                types.iter().any(|t| FILE_TYPES.contains(&t.as_str())),
                Ordering::Relaxed,
            );
            clipboard.generation.store(generation, Ordering::Relaxed);
        }
    }));
    let foreground = cx.foreground_executor().clone();
    let reads = foreground.clone();
    foreground
        .spawn(async move {
            while let Ok(request) = rx.recv_async().await {
                match request {
                    Request::Set(item, reply) => {
                        let _ = reply.send(native.write(item).map_err(io::Error::other));
                    }
                    Request::Read(reply) => {
                        let Some((seq, task)) = native.read(&FILE_TYPES) else {
                            let _ = reply.send(Ok(None));
                            continue;
                        };
                        reads
                            .spawn(async move {
                                let result = task
                                    .await
                                    .map(|bytes| parse(&bytes).map(|files| (files, seq)))
                                    .map_err(io::Error::other);
                                let _ = reply.send(result);
                            })
                            .detach();
                    }
                    Request::Clear(seq) => native.clear_if(seq),
                }
            }
        })
        .detach();
}

impl Clipboard {
    pub(super) fn set(&self, files: ClipboardFiles) -> io::Result<u32> {
        let entries = FILE_TYPES
            .into_iter()
            .map(|mime| ClipboardEntry::Mime {
                mime_type: mime.to_owned(),
                bytes: file_list(&files, mime == FILE_TYPES[0]),
            })
            .collect();
        let (reply, rx) = flume::bounded(1);
        self.requests
            .send(Request::Set(ClipboardItem { entries }, reply))
            .map_err(io::Error::other)?;
        rx.recv().map_err(io::Error::other)?
    }

    pub(super) fn get(&self) -> ReadReply {
        let (reply, rx) = flume::bounded(1);
        self.requests
            .send(Request::Read(reply))
            .map_err(io::Error::other)?;
        rx.recv().map_err(io::Error::other)?
    }

    pub(super) fn sequence(&self) -> u32 {
        self.generation.load(Ordering::Relaxed)
    }

    pub(super) fn has_files(&self) -> bool {
        self.files.load(Ordering::Relaxed)
    }

    pub(super) fn clear_if(&self, seq: u32) {
        let _ = self.requests.send(Request::Clear(seq));
    }
}
