//! Desktop artwork for the same file categories as Arke's bundled icons. GPUI caches both hits
//! and misses by kind and physical size; browsing a folder never opens its files for their icons.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use arke_core::filetype::FileKind;
use gpui::{App, Asset, DevicePixels, RenderImage, SvgSize};

static ENABLED: AtomicBool = AtomicBool::new(false);
static THEME: LazyLock<String> = LazyLock::new(arke_platform::linux::desktop_settings::icon_theme);

pub(crate) fn apply(enabled: bool) -> bool {
    ENABLED.swap(enabled, Ordering::Relaxed) != enabled
}

pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub(crate) enum Artwork {}

impl Asset for Artwork {
    type Source = (FileKind, u32);
    type Output = Option<Arc<RenderImage>>;

    fn load(
        (kind, side): Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let renderer = cx.svg_renderer();
        async move {
            let name = match kind {
                FileKind::Folder => "folder",
                FileKind::Image => "image-x-generic",
                FileKind::Video => "video-x-generic",
                FileKind::Audio => "audio-x-generic",
                FileKind::Archive => "package-x-generic",
                FileKind::Code => "text-x-script",
                FileKind::Text => "text-x-generic",
                FileKind::Pdf => "application-pdf",
                FileKind::Document => "x-office-document",
                FileKind::Spreadsheet => "x-office-spreadsheet",
                FileKind::Presentation => "x-office-presentation",
                FileKind::Executable => "application-x-executable",
                FileKind::Shortcut => "emblem-symbolic-link",
                FileKind::Font => "font-x-generic",
                FileKind::DiskImage => "media-optical",
                FileKind::Other => "application-octet-stream",
            };
            let path = freedesktop_icons::lookup(name)
                .with_size(u16::try_from(side).ok()?)
                .with_theme(&THEME)
                .find()?;
            let bytes = std::fs::read(&path).ok()?;
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
            {
                let px = DevicePixels(i32::try_from(side).ok()?);
                let svg = renderer.parse_svg(&bytes).ok()?;
                return renderer
                    .render_parsed(&svg, SvgSize::Size(gpui::size(px, px)))
                    .ok();
            }
            crate::media::to_render_image(arke_core::thumbs::decode_thumbnail(&bytes, side).ok()?)
        }
    }
}
