//! A tiny indenting XML writer for the OOXML parts.
//!
//! Kept deliberately small: OOXML parts are regular, so a ~80-line builder
//! with escaping is easier to audit than a full XML library.

/// Escape text/attribute content per XML 1.0.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// Serialize a parsed source element without an XML declaration so it can be
/// placed inside another OOXML part.
pub(super) fn fragment(element: &xmltree::Element) -> crate::Result<String> {
    let mut bytes = Vec::new();
    let options = xmltree::EmitterConfig::new().write_document_declaration(false);
    element
        .write_with_config(&mut bytes, options)
        .map_err(|err| crate::Error::Invalid(format!("write OOXML {}: {err}", element.name)))?;
    String::from_utf8(bytes)
        .map_err(|err| crate::Error::Invalid(format!("encode OOXML {}: {err}", element.name)))
}

pub(super) fn parse_fragment(
    input: &str,
    namespace: &str,
    name: &str,
) -> crate::Result<xmltree::Element> {
    let element = xmltree::Element::parse(input.as_bytes())
        .map_err(|err| crate::Error::Invalid(format!("parse OOXML {name}: {err}")))?;
    if element.name != name || element.namespace.as_deref() != Some(namespace) {
        return Err(crate::Error::Invalid(format!(
            "expected OOXML {name} in {namespace}"
        )));
    }
    Ok(element)
}

/// A minimal XML writer producing one document (with prolog) in memory.
#[derive(Debug, Default)]
pub struct Xml {
    buf: String,
    indent: usize,
}

impl Xml {
    /// Create a writer that already carries the XML prolog.
    pub fn new() -> Self {
        Self {
            buf: String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n"),
            indent: 0,
        }
    }

    /// Open an element with attributes (may be empty).
    pub fn start(&mut self, name: &str, attrs: &[(&str, &str)]) {
        self.push_open(name, attrs);
        self.indent += 1;
        self.buf.push('\n');
    }

    /// Close an element opened by [`Xml::start`].
    pub fn end(&mut self, name: &str) {
        self.indent -= 1;
        self.write_indent();
        self.buf.push_str("</");
        self.buf.push_str(name);
        self.buf.push_str(">\n");
    }

    /// A self-closing element.
    pub fn leaf(&mut self, name: &str, attrs: &[(&str, &str)]) {
        self.write_indent();
        self.buf.push('<');
        self.buf.push_str(name);
        for (key, value) in attrs {
            self.buf.push(' ');
            self.buf.push_str(key);
            self.buf.push_str("=\"");
            self.buf.push_str(&escape(value));
            self.buf.push('"');
        }
        self.buf.push_str("/>\n");
    }

    /// Escaped text content (no line break or indentation around it).
    pub fn text(&mut self, text: &str) {
        self.buf.push_str(&escape(text));
    }

    /// `name` containing the escaped `text` as its only content, with no
    /// line breaks or indentation: in DrawingML the `<a:t>` content is
    /// significant whitespace, so a formatting newline would render as an
    /// empty first line and shift the whole text block (visible with
    /// `anchor="ctr"`).
    pub fn text_elem(&mut self, name: &str, text: &str) {
        self.write_indent();
        self.buf.push('<');
        self.buf.push_str(name);
        self.buf.push('>');
        self.buf.push_str(&escape(text));
        self.buf.push_str("</");
        self.buf.push_str(name);
        self.buf.push_str(">\n");
    }

    /// `name` (with `attrs`) containing the escaped `text` as its only
    /// content and no surrounding formatting whitespace (same rule as
    /// [`Xml::text_elem`]).
    pub fn inline_text(&mut self, name: &str, attrs: &[(&str, &str)], text: &str) {
        self.write_indent();
        self.buf.push('<');
        self.buf.push_str(name);
        for (key, value) in attrs {
            self.buf.push(' ');
            self.buf.push_str(key);
            self.buf.push_str("=\"");
            self.buf.push_str(&escape(value));
            self.buf.push('"');
        }
        self.buf.push('>');
        self.buf.push_str(&escape(text));
        self.buf.push_str("</");
        self.buf.push_str(name);
        self.buf.push_str(">\n");
    }

    /// Append a serialized OOXML element prepared by `fragment`.
    pub(super) fn append_fragment(&mut self, fragment: &str) {
        self.write_indent();
        self.buf.push_str(fragment);
        self.buf.push('\n');
    }

    /// Emit the document and return the final string.
    pub fn into_string(self) -> String {
        self.buf
    }

    fn push_open(&mut self, name: &str, attrs: &[(&str, &str)]) {
        self.write_indent();
        self.buf.push('<');
        self.buf.push_str(name);
        for (key, value) in attrs {
            self.buf.push(' ');
            self.buf.push_str(key);
            self.buf.push_str("=\"");
            self.buf.push_str(&escape(value));
            self.buf.push('"');
        }
        self.buf.push('>');
    }

    fn write_indent(&mut self) {
        for _ in 0..self.indent {
            self.buf.push_str("  ");
        }
    }
}
