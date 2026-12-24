//! Embedded stylesheet for `org.nixos.SystemSettings`.

pub const STYLE_CSS: &str = include_str!("style.css");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popover_contents_retain_opaque_surface_background() {
        assert!(
            !STYLE_CSS.contains("window.macos-system-settings contents,"),
            "descendant `contents` reset would strip ComboRow/DropDown popover backgrounds"
        );
        assert!(STYLE_CSS.contains("window.macos-system-settings > contents,"));
        assert!(STYLE_CSS.contains("window.macos-system-settings popover > contents"));
        assert!(STYLE_CSS.contains("--ss-popover-bg"));
    }
}
