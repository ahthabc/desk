#[test]
fn supports_only_the_local_logind_x11_display() {
    for de in ["GNOME", "ubuntu:GNOME", "KDE", "plasma"] {
        assert!(supported("x11", de, ":0", ":0"));
        assert!(!supported("wayland", de, ":0", ":0"));
        assert!(!supported("x11", de, ":0", ":1"));
        assert!(!supported("x11", de, "remote:0", "remote:0"));
    }
    assert!(!supported("x11", "XFCE", ":0", ":0"));
}

pub(crate) fn supported(kind: &str, desktop: &str, display: &str, local: &str) -> bool {
    kind == "x11"
        && display == local
        && display
            .strip_prefix(':')
            .is_some_and(|s| s.parse::<u16>().is_ok())
        && desktop.split(':').any(|name| {
            matches!(
                name.to_ascii_lowercase().as_str(),
                "gnome" | "kde" | "plasma"
            )
        })
}
