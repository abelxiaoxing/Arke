//! HTTPS GETs for update checks and downloads, through the system's own HTTP stack so its
//! certificate store and proxy settings apply (Windows: WinHTTP, `platform/src/windows/http.rs`).
//! Call from a background thread.

pub(crate) use arke_platform::http::HttpError;

/// What Arke's requests call themselves (the User-Agent): `Arke/<version>`.
fn user_agent() -> String {
    format!("Arke/{}", crate::build_info::VERSION)
}

/// GETs `url` and returns the body as text.
#[cfg(windows)]
pub(crate) fn get_text(url: &str, headers: &[&str]) -> Result<String, HttpError> {
    super::windows::http::get_text(&user_agent(), url, headers)
}

/// [`get_text`] through the HTTP proxy `proxy` (`host:port`) when given.
#[cfg(windows)]
pub(crate) fn get_text_via(
    url: &str,
    headers: &[&str],
    proxy: Option<&str>,
) -> Result<String, HttpError> {
    super::windows::http::get_text_via(&user_agent(), url, headers, proxy)
}

/// GETs `url` into `file`, continuing after what the file already holds (a download stopped
/// earlier). `progress(done, total)` counts the whole file and returns `false` to stop
/// ([`HttpError::Stopped`]). Through the HTTP proxy `proxy` (`host:port`) when given.
#[cfg(windows)]
pub(crate) fn get_resumed_via(
    url: &str,
    file: &mut std::fs::File,
    progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
    proxy: Option<&str>,
) -> Result<(), HttpError> {
    super::windows::http::get_resumed_via(&user_agent(), url, file, progress, proxy)
}

// Linux: no HTTPS client of Arke's yet. The system's certificate store and proxy settings have
// no stack here that a Rust program can call as WinHTTP's, so until Arke has a client (with the
// system's certificates), update checks say that they can't be made.

#[cfg(target_os = "linux")]
fn no_client(url: &str) -> HttpError {
    log::info!("update check skipped, no HTTPS client on Linux yet: {url}");
    HttpError::System("no HTTPS client on this system yet".into())
}

#[cfg(target_os = "linux")]
pub(crate) fn get_text(url: &str, _headers: &[&str]) -> Result<String, HttpError> {
    Err(no_client(url))
}

#[cfg(target_os = "linux")]
pub(crate) fn get_text_via(
    url: &str,
    _headers: &[&str],
    _proxy: Option<&str>,
) -> Result<String, HttpError> {
    Err(no_client(url))
}

#[cfg(target_os = "linux")]
pub(crate) fn get_resumed_via(
    url: &str,
    _file: &mut std::fs::File,
    _progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
    _proxy: Option<&str>,
) -> Result<(), HttpError> {
    Err(no_client(url))
}
