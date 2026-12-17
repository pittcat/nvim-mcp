use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Represents a single terminal cell.
#[derive(Clone, Debug, Default, Eq)]
pub struct Cell {
    contents: String,
    wide: bool,
    wide_continuation: bool,
    attrs: crate::attrs::Attrs,
}

impl PartialEq<Self> for Cell {
    fn eq(&self, other: &Self) -> bool {
        self.wide == other.wide
            && self.wide_continuation == other.wide_continuation
            && self.attrs == other.attrs
            && self.contents == other.contents
    }
}

impl Cell {
    pub(crate) fn set(&mut self, c: char, a: crate::attrs::Attrs) {
        self.contents.clear();
        self.contents.push(c);
        self.wide_continuation = false;
        self.wide = c.width().unwrap_or(1) > 1;
        self.attrs = a;
    }

    pub(crate) fn append(&mut self, c: char) {
        if self.contents.is_empty() {
            self.contents.push(' ');
        }
        self.contents.push(c);
        self.wide = UnicodeWidthStr::width(self.contents.as_str()) > 1;
    }


    pub(crate) fn clear(&mut self, attrs: crate::attrs::Attrs) {
        self.contents.clear();
        self.wide = false;
        self.wide_continuation = false;
        self.attrs = attrs;
    }

    /// Returns the text contents of the cell.
    #[must_use]
    pub fn contents(&self) -> String {
        self.contents.clone()
    }

    /// Returns whether the cell contains any text data.
    #[must_use]
    pub fn has_contents(&self) -> bool {
        !self.contents.is_empty()
    }

    /// Returns whether the text data in the cell represents a wide character.
    #[must_use]
    pub fn is_wide(&self) -> bool {
        self.wide
    }

    /// Returns whether the cell contains the second half of a wide character.
    #[must_use]
    pub fn is_wide_continuation(&self) -> bool {
        self.wide_continuation
    }

    pub(crate) fn set_wide_continuation(&mut self, wide: bool) {
        self.wide_continuation = wide;
    }

    pub(crate) fn attrs(&self) -> &crate::attrs::Attrs {
        &self.attrs
    }

    /// Returns the foreground color of the cell.
    #[must_use]
    pub fn fgcolor(&self) -> crate::attrs::Color {
        self.attrs.fgcolor
    }

    /// Returns the background color of the cell.
    #[must_use]
    pub fn bgcolor(&self) -> crate::attrs::Color {
        self.attrs.bgcolor
    }

    /// Returns whether the cell should be rendered with the bold text
    /// attribute.
    #[must_use]
    pub fn bold(&self) -> bool {
        self.attrs.bold()
    }

    /// Returns whether the cell should be rendered with the italic text
    /// attribute.
    #[must_use]
    pub fn italic(&self) -> bool {
        self.attrs.italic()
    }

    /// Returns whether the cell should be rendered with the underlined text
    /// attribute.
    #[must_use]
    pub fn underline(&self) -> bool {
        self.attrs.underline()
    }

    /// Returns whether the cell should be rendered with the inverse text
    /// attribute.
    #[must_use]
    pub fn inverse(&self) -> bool {
        self.attrs.inverse()
    }
}
