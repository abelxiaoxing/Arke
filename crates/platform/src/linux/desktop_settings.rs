//! What the desktop is set to, as its own file managers follow it: whether one click opens an
//! item, the interface and monospace fonts, and whether hidden files are shown. Read where the
//! desktop keeps it: GNOME's settings through `gsettings` (dconf), KDE's `kdeglobals`, GTK's
//! `settings.ini`. The color scheme isn't here: GPUI follows the desktop's portal for it.
//!
//! `read` is for a background thread (`gsettings` is a program); `Desktop::probe` keeps one
//! reading for the process.

use std::path::PathBuf;
use std::sync::OnceLock;

use crate::linux::ini::Ini;

/// How an item opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    /// GNOME Files' and Dolphin's default for a mouse: a double click opens.
    Double,
    /// Dolphin's default: a single click opens (a selection is by hovering).
    Single,
}

/// The desktop's settings, those it has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Desktop {
    /// How the desktop opens an item, where it says.
    pub click: Option<Click>,
    /// A font specification: the family, then the size ("Cantarell 11").
    pub ui_font: Option<String>,
    /// The monospace font, in the same form.
    pub mono_font: Option<String>,
    /// Whether hidden files are shown by default, where the desktop has that setting.
    pub show_hidden: Option<bool>,
}

static PROBED: OnceLock<Desktop> = OnceLock::new();

impl Desktop {
    /// The reading kept for the process: taken now if none was.
    pub fn probe() -> &'static Self {
        PROBED.get_or_init(Self::read)
    }

    /// Reads the desktop's settings from wherever this desktop keeps them.
    pub fn read() -> Self {
        let mut desktop = Self::default();
        let kde = kde_globals();
        let gnome = |key: &str| gsettings("org.gnome.desktop.interface", key);
        // Click: GNOME's policy, KDE's SingleClick (true unless the user turned it off).
        desktop.click = match gnome("click-policy").as_deref() {
            Some("single") => Some(Click::Single),
            Some("double") => Some(Click::Double),
            _ => kde
                .as_ref()
                .and_then(|ini| ini.group("KDE"))
                .and_then(|g| g.get("SingleClick", ""))
                .map(|v| {
                    if v == "true" {
                        Click::Single
                    } else {
                        Click::Double
                    }
                }),
        };
        // Fonts.
        desktop.ui_font = gnome("font-name").or_else(|| {
            kde.as_ref()
                .and_then(|ini| ini.group("General"))
                .and_then(|g| g.get("font", ""))
                .and_then(kde_font)
        });
        desktop.mono_font = gnome("monospace-font-name").or_else(|| {
            kde.as_ref()
                .and_then(|ini| ini.group("General"))
                .and_then(|g| g.get("fixed", ""))
                .and_then(kde_font)
        });
        desktop.show_hidden = gsettings("org.gnome.nautilus.preferences", "show-hidden-files")
            .map(|v| v == "true")
            .or_else(|| {
                kde.as_ref()
                    .and_then(|ini| ini.group("KDE"))
                    .and_then(|g| g.get("ShowHiddenFiles", ""))
                    .map(|v| v == "true")
            });
        desktop
    }
}

/// Icon theme for file and folder icons. Only called by the icon loader, never on the UI thread.
pub fn icon_theme() -> String {
    let kde = || {
        kde_globals()?
            .group("Icons")?
            .get("Theme", "")
            .map(str::to_owned)
    };
    let gtk = || {
        let config = config_home()?;
        ["gtk-4.0", "gtk-3.0"].iter().find_map(|version| {
            let text = std::fs::read_to_string(config.join(version).join("settings.ini")).ok()?;
            Ini::parse(&text)
                .group("Settings")?
                .get("gtk-icon-theme-name", "")
                .map(str::to_owned)
        })
    };
    let gnome = || gsettings("org.gnome.desktop.interface", "icon-theme");
    let desktops = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let has = |name: &str| desktops.split(':').any(|d| d.eq_ignore_ascii_case(name));
    (if has("KDE") {
        kde().or_else(gtk).or_else(gnome)
    } else if has("GNOME") {
        gnome().or_else(gtk)
    } else {
        gtk().or_else(gnome).or_else(kde)
    })
    .filter(|name| !name.is_empty())
    .unwrap_or_else(|| "hicolor".into())
}

/// A setting of GNOME's, through `gsettings`: the value without its quotes, `None` where there
/// is no GNOME (no `gsettings`, no schema, no D-Bus session).
fn gsettings(schema: &str, key: &str) -> Option<String> {
    let output = std::process::Command::new("gsettings")
        .args(["get", schema, key])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let value = value
        .trim_start_matches('\'')
        .trim_end_matches('\'')
        .to_owned();
    (!value.is_empty()).then_some(value)
}

/// KDE's `~/.config/kdeglobals`.
fn kde_globals() -> Option<Ini> {
    let config = config_home()?;
    let text = std::fs::read_to_string(config.join("kdeglobals")).ok()?;
    Some(Ini::parse(&text))
}

/// `XDG_CONFIG_HOME`, else `~/.config`.
fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| {
            std::env::var_os("HOME").map(|home| {
                let mut path = PathBuf::from(home);
                path.push(".config");
                path.into_os_string()
            })
        })
        .map(PathBuf::from)
}

/// "Noto Sans,10,-1,5,50,0,0,0,0,0" (KDE's font form) as "Noto Sans 10".
fn kde_font(spec: &str) -> Option<String> {
    let mut parts = spec.split(',');
    let family = parts.next()?.trim();
    let size = parts.next().unwrap_or("").trim();
    (!family.is_empty()).then(|| match size.parse::<u32>() {
        Ok(size) => format!("{family} {size}"),
        Err(_) => family.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kde_fonts_read_from_their_specification() {
        assert_eq!(
            kde_font("Noto Sans,10,-1,5,50,0,0,0,0,0").as_deref(),
            Some("Noto Sans 10")
        );
        assert_eq!(
            kde_font("Noto Sans,10.5,-1,5,50,0,0,0,0,0").as_deref(),
            Some("Noto Sans")
        );
        assert_eq!(
            kde_font("Hack,11,-1,5,50,0,0,0,0,0,Regular").as_deref(),
            Some("Hack 11")
        );
        assert_eq!(kde_font(",,,"), None);
    }

    #[test]
    fn a_reading_never_fails() {
        // Whatever desktop this runs on, the reading is a value.
        let _ = Desktop::probe();
    }
}
