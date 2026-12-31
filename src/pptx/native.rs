//! Preserve the OPC parts that PPTD cannot fully model. The converted PPTD
//! remains the edit surface; its changes are applied to the original drawings.
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::ops::Range;
use std::path::Path;

use roxmltree::{Document, Node};
use serde::{Deserialize, Serialize};

use crate::pptd::{Element, Page, Presentation, Project, Theme};
use crate::{Error, Result};

use super::media::MediaRegistry;
use super::opc::{ns, rel_kind};
use super::package::PackageEntry;
use super::render::{self, RenderCtx};
use super::xml::{Xml, escape};

#[derive(Serialize, Deserialize)]
pub(super) struct Snapshot {
    pub presentation: Presentation,
    pub pages: Vec<Page>,
    pub presentation_part: String,
    pub slides: Vec<String>,
    pub media: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize)]
struct Native {
    snapshot: Snapshot,
    parts: Vec<String>,
}

pub(super) fn save(zip: &mut zip::ZipArchive<File>, root: &Path, snapshot: Snapshot) -> Result<()> {
    let store = root.join(
        snapshot
            .presentation
            .pptx_parts
            .as_ref()
            .expect("native store"),
    );
    fs::create_dir_all(&store).map_err(|source| Error::Io {
        path: store.clone(),
        source,
    })?;
    let store = contained(root, &store)?;
    let mut parts = Vec::new();
    let mut unique = HashSet::new();
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(|e| invalid(e.to_string()))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_owned();
        if entry.enclosed_name().is_none()
            || name.split('/').any(|part| matches!(part, "" | "." | ".."))
            || name.contains('\\')
            || !unique.insert(name.clone())
        {
            return Err(invalid(format!(
                "invalid or duplicate package part {name:?}"
            )));
        }
        let filename = store.join(parts.len().to_string());
        let mut output = open_output(&filename)?;
        io::copy(&mut entry, &mut output).map_err(|source| Error::Io {
            path: filename,
            source,
        })?;
        parts.push(name);
    }
    let state = Native { snapshot, parts };
    let manifest = store.join("manifest.yml");
    serde_yaml::to_writer(open_output(&manifest)?, &state)
        .map_err(|e| invalid(format!("write native manifest: {e}")))
}

fn open_output(path: &Path) -> Result<File> {
    if path.is_symlink() {
        return Err(invalid(format!(
            "unexpected symbolic link {}",
            path.display()
        )));
    }
    File::create(path).map_err(|source| Error::Io {
        path: path.to_owned(),
        source,
    })
}

fn contained(root: &Path, path: &Path) -> Result<std::path::PathBuf> {
    let canonical = |path: &Path| {
        path.canonicalize().map_err(|source| Error::Io {
            path: path.to_owned(),
            source,
        })
    };
    let path = canonical(path)?;
    if !path.starts_with(canonical(root)?) {
        return Err(invalid(format!(
            "path {} escapes the project",
            path.display()
        )));
    }
    Ok(path)
}

fn read(root: &Path, path: &Path) -> Result<Vec<u8>> {
    let path = contained(root, path)?;
    fs::read(&path).map_err(|source| Error::Io { path, source })
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

fn parse(input: &str) -> Result<Document<'_>> {
    Document::parse(input).map_err(|e| invalid(format!("parse native OOXML: {e}")))
}

fn part<'a>(parts: &'a BTreeMap<String, Vec<u8>>, name: &str) -> Result<&'a str> {
    let bytes = parts
        .get(name)
        .ok_or_else(|| invalid(format!("missing native package part {name}")))?;
    std::str::from_utf8(bytes).map_err(|e| invalid(format!("decode native part {name}: {e}")))
}

fn update(
    parts: &mut BTreeMap<String, Vec<u8>>,
    name: &str,
    f: impl FnOnce(&str) -> Result<String>,
) -> Result<()> {
    let result = f(part(parts, name)?)?;
    parts.insert(name.to_owned(), result.into_bytes());
    Ok(())
}

pub(super) fn build(project: &Project, store: &str) -> Result<Vec<PackageEntry>> {
    let root = &project.root_dir;
    let store = root.join(store);
    let Native {
        snapshot: state,
        parts: part_names,
    } = serde_yaml::from_slice(&read(root, &store.join("manifest.yml"))?)
        .map_err(|e| invalid(format!("read native manifest: {e}")))?;
    if state.slides.len() != state.pages.len()
        || state.slides.len() != state.presentation.pages.len()
    {
        return Err(invalid("inconsistent native slide manifest"));
    }
    let mut parts = BTreeMap::new();
    for (index, name) in part_names.into_iter().enumerate() {
        let data = read(root, &store.join(index.to_string()))?;
        if parts.insert(name.clone(), data).is_some() {
            return Err(invalid(format!("duplicate native package part {name}")));
        }
    }

    let mut baseline = state.presentation.clone();
    baseline.title = project.presentation.title.clone();
    baseline.size = project.presentation.size;
    baseline.pages.clone_from(&project.presentation.pages);
    if baseline != project.presentation {
        return Err(Error::Unsupported(
            "editing native presentation theme or layout definitions".into(),
        ));
    }

    let mut order = Vec::new();
    let mut seen = HashSet::new();
    for name in &project.presentation.pages {
        let index = state
            .presentation
            .pages
            .iter()
            .position(|old| old == name)
            .ok_or_else(|| Error::Unsupported(format!("adding or renaming native page {name}")))?;
        if !seen.insert(index) {
            return Err(invalid(format!("duplicate native page {name}")));
        }
        order.push(index);
    }
    if project.presentation.pages != state.presentation.pages
        || project.presentation.size != state.presentation.size
    {
        update(&mut parts, &state.presentation_part, |input| {
            let doc = parse(input)?;
            let mut changes = Vec::new();
            if project.presentation.pages != state.presentation.pages {
                let list = child(doc.root_element(), ns::PRESENTATIONML, "sldIdLst")
                    .ok_or_else(|| invalid("missing native slide list"))?;
                let entries: Vec<_> = list.children().filter(Node::is_element).collect();
                if entries.len() != state.slides.len() {
                    return Err(invalid("native slide list does not match manifest"));
                }
                if let (Some(first), Some(last)) = (entries.first(), entries.last()) {
                    changes.push((
                        first.range().start..last.range().end,
                        order.iter().map(|&i| &input[entries[i].range()]).collect(),
                    ));
                }
            }
            if project.presentation.size != state.presentation.size {
                let size = child(doc.root_element(), ns::PRESENTATIONML, "sldSz")
                    .ok_or_else(|| invalid("missing native slide size"))?;
                for (name, value) in [
                    ("cx", project.presentation.size.width),
                    ("cy", project.presentation.size.height),
                ] {
                    let attr = size
                        .attribute_node(name)
                        .ok_or_else(|| invalid("incomplete native slide size"))?;
                    changes.push((attr.range_value(), render::emu(value).to_string()));
                }
            }
            Ok(apply(input, changes))
        })?;
    }
    if project.presentation.title != state.presentation.title {
        update_title(&mut parts, project.presentation.title.as_deref())?;
    }

    // Keep the source relationships, and let changes to exported media files
    // flow back into the package. Missing unused media may have been removed.
    for (name, basename) in &state.media {
        let path = root.join("media").join(basename);
        if path.exists() {
            parts.insert(name.clone(), read(root, &path)?);
        }
    }

    for (&index, page) in order.iter().zip(&project.pages) {
        let original = &state.pages[index];
        if original != page {
            edit_slide(&mut parts, &state.slides[index], original, page, project)?;
        }
    }
    Ok(parts
        .into_iter()
        .map(|(name, data)| PackageEntry::opaque(name, data))
        .collect())
}

fn child<'a, 'i>(node: Node<'a, 'i>, ns: &str, name: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|n| n.has_tag_name((ns, name)))
}

type Changes = Vec<(Range<usize>, String)>;

fn apply(input: &str, mut edits: Changes) -> String {
    if edits.is_empty() {
        return input.to_owned();
    }
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    let mut result = String::new();
    let mut cursor = 0;
    for (range, replacement) in edits {
        result.push_str(&input[cursor..range.start]);
        result.push_str(&replacement);
        cursor = range.end;
    }
    result.push_str(&input[cursor..]);
    result
}

fn update_title(parts: &mut BTreeMap<String, Vec<u8>>, title: Option<&str>) -> Result<()> {
    let core = relationship_target(parts, "", "/metadata/core-properties")?.ok_or_else(|| {
        Error::Unsupported("setting a title without a core properties part".into())
    })?;
    update(parts, &core, |input| {
        let doc = parse(input)?;
        let root = doc.root_element();
        let existing = child(root, ns::DC, "title");
        let replacement = title.map_or_else(String::new, |value| {
            format!(
                "<dc:title xmlns:dc=\"{}\">{}</dc:title>",
                ns::DC,
                escape(value)
            )
        });
        if let Some(existing) = existing {
            Ok(apply(input, vec![(existing.range(), replacement)]))
        } else {
            append_children(input, root, &replacement)
        }
    })
}

fn relationship_target(
    parts: &BTreeMap<String, Vec<u8>>,
    owner: &str,
    kind: &str,
) -> Result<Option<String>> {
    let rels = super::import::rels_part(owner);
    if !parts.contains_key(&rels) {
        return Ok(None);
    }
    let doc = parse(part(parts, &rels)?)?;
    Ok(doc
        .root_element()
        .children()
        .find(|node| {
            node.attribute("Type").is_some_and(|ty| ty.ends_with(kind))
                && node.attribute("TargetMode") != Some("External")
        })
        .and_then(|rel| rel.attribute("Target"))
        .map(|target| super::import::resolve_target(owner, target)))
}

fn append_children(input: &str, parent: Node<'_, '_>, payload: &str) -> Result<String> {
    let (range, replacement) = insert_children(input, parent, payload)?;
    Ok(apply(input, vec![(range, replacement)]))
}

fn insert_children(
    input: &str,
    parent: Node<'_, '_>,
    payload: &str,
) -> Result<(Range<usize>, String)> {
    let range = parent.range();
    if input[range.clone()].ends_with("/>") {
        let start_tag = &input[range.clone()];
        let end = start_tag
            .find(|c: char| c.is_whitespace() || c == '/')
            .ok_or_else(|| invalid("invalid native XML start tag"))?;
        let name = &start_tag[1..end];
        Ok((range.end - 2..range.end, format!(">{payload}</{name}>")))
    } else {
        let end = input[range.clone()]
            .rfind("</")
            .ok_or_else(|| invalid("missing native XML end tag"))?;
        let position = range.start + end;
        Ok((position..position, payload.into()))
    }
}

fn drawing_id(node: Node<'_, '_>) -> Option<u32> {
    node.children()
        .filter(Node::is_element)
        .find_map(|nv| child(nv, ns::PRESENTATIONML, "cNvPr"))?
        .attribute("id")?
        .parse()
        .ok()
}

fn edit_slide(
    parts: &mut BTreeMap<String, Vec<u8>>,
    path: &str,
    original: &Page,
    page: &Page,
    project: &Project,
) -> Result<()> {
    if page.layout != original.layout
        || page.groups != original.groups
        || page.animations != original.animations
    {
        return Err(Error::Unsupported(
            "editing native layout assignment, group definitions or animation definitions".into(),
        ));
    }
    if page.notes != original.notes {
        edit_notes(parts, path, page.notes.as_deref())?;
    }
    if page.elements == original.elements && page.background == original.background {
        return Ok(());
    }
    let theme = project.presentation.theme.as_ref();
    let mut media = SlideMedia::new(project);
    update(parts, path, |input| {
        let doc = parse(input)?;
        let csld = child(doc.root_element(), ns::PRESENTATIONML, "cSld")
            .ok_or_else(|| invalid("missing native slide content"))?;
        let tree = child(csld, ns::PRESENTATIONML, "spTree")
            .ok_or_else(|| invalid("missing native shape tree"))?;
        let ids: BTreeMap<_, _> = tree
            .descendants()
            .filter(|n| n.tag_name().name() != "spTree")
            .filter_map(|n| drawing_id(n).map(|id| (id, n)))
            .collect();
        let mut next_id = drawing_id(tree)
            .unwrap_or(1)
            .max(ids.keys().copied().max().unwrap_or(1));
        let baseline: BTreeMap<_, _> = original
            .elements
            .iter()
            .filter_map(|e| e.common().pptx_shape_id.map(|id| (id, e)))
            .collect();
        let mut used_ids = HashSet::new();
        let mut replacements = BTreeMap::new();
        let mut additions = String::new();
        for element in &page.elements {
            let Some(id) = element.common().pptx_shape_id else {
                if element.common().group_id.is_some() {
                    return Err(Error::Unsupported(
                        "adding a drawing inside a native group".into(),
                    ));
                }
                next_id = next_id
                    .checked_add(1)
                    .ok_or_else(|| invalid("drawing id overflow"))?;
                let rendered = media.render(element, theme, next_id)?;
                additions.push_str(&standalone(&rendered));
                continue;
            };
            if !used_ids.insert(id) {
                return Err(invalid(format!("duplicate native drawing ID {id}")));
            }
            let before = baseline
                .get(&id)
                .ok_or_else(|| invalid(format!("unknown native drawing ID {id}")))?;
            let source = ids
                .get(&id)
                .ok_or_else(|| invalid(format!("missing native drawing ID {id}")))?;
            if source.parent() != Some(tree)
                && (before.common().bounds != element.common().bounds
                    || before.common().rotation != element.common().rotation
                    || before.common().flip != element.common().flip)
            {
                return Err(Error::Unsupported(
                    "editing a native grouped drawing's slide-space transform".into(),
                ));
            }
            if before.common().group_id != element.common().group_id {
                return Err(Error::Unsupported(
                    "moving drawings between native groups".into(),
                ));
            }
            if *before != element {
                let old = media.render(before, theme, id)?;
                let new = media.render(element, theme, id)?;
                replacements.insert(id, merge_drawing(input, *source, &old, &new)?);
            }
        }
        let mut changes = Vec::new();
        for id in baseline.keys().filter(|id| !used_ids.contains(id)) {
            let source = ids[id];
            if doc.descendants().any(|node| {
                matches!(node.tag_name().name(), "spTgt" | "stCxn" | "endCxn")
                    && node
                        .attribute(if node.tag_name().name() == "spTgt" {
                            "spid"
                        } else {
                            "id"
                        })
                        .and_then(|id| id.parse::<u32>().ok())
                        == Some(*id)
            }) {
                return Err(Error::Unsupported(format!(
                    "deleting native drawing {id} referenced by an animation or connector"
                )));
            }
            changes.push((source.range(), String::new()));
        }
        let old_order: Vec<_> = original
            .elements
            .iter()
            .filter_map(|e| e.common().pptx_shape_id)
            .filter(|id| used_ids.contains(id))
            .collect();
        let new_order: Vec<_> = page
            .elements
            .iter()
            .filter_map(|e| e.common().pptx_shape_id)
            .collect();
        if old_order != new_order {
            if new_order.iter().any(|id| ids[id].parent() != Some(tree)) {
                return Err(Error::Unsupported(
                    "reordering native grouped drawings".into(),
                ));
            }
            for (slot, item) in old_order.into_iter().zip(new_order) {
                let xml = replacements
                    .remove(&item)
                    .unwrap_or_else(|| input[ids[&item].range()].into());
                changes.push((ids[&slot].range(), xml));
            }
        } else {
            for (id, xml) in replacements {
                changes.push((ids[&id].range(), xml));
            }
        }
        if !additions.is_empty() {
            if let Some(extension) = child(tree, ns::PRESENTATIONML, "extLst") {
                let position = extension.range().start;
                changes.push((position..position, additions));
            } else {
                changes.push(insert_children(input, tree, &additions)?);
            }
        }
        if page.background != original.background {
            let xml = media.background(page, theme)?;
            if let Some(background) = child(csld, ns::PRESENTATIONML, "bg") {
                changes.push((background.range(), xml));
            } else {
                let position = tree.range().start;
                changes.push((position..position, xml));
            }
        }
        Ok(apply(input, changes))
    })?;
    media.finish(parts, path)
}

fn edit_notes(
    parts: &mut BTreeMap<String, Vec<u8>>,
    path: &str,
    notes: Option<&str>,
) -> Result<()> {
    let target = relationship_target(parts, path, "/notesSlide")?.ok_or_else(|| {
        Error::Unsupported("adding notes to a slide without a native notes part".into())
    })?;
    update(parts, &target, |input| {
        let doc = parse(input)?;
        let body =
            notes_body(&doc).ok_or_else(|| invalid("missing native speaker notes placeholder"))?;
        let paragraphs: Vec<_> = body
            .children()
            .filter(|p| p.has_tag_name((ns::DRAWINGML, "p")))
            .collect();
        let text = notes
            .unwrap_or_default()
            .split('\n')
            .map(|line| {
                standalone(&format!(
                    "<a:p><a:r><a:t>{}</a:t></a:r></a:p>",
                    escape(line)
                ))
            })
            .collect::<String>();
        if let (Some(first), Some(last)) = (paragraphs.first(), paragraphs.last()) {
            Ok(apply(
                input,
                vec![(first.range().start..last.range().end, text)],
            ))
        } else {
            append_children(input, body, &text)
        }
    })
}

fn notes_body<'a, 'i>(doc: &'a Document<'i>) -> Option<Node<'a, 'i>> {
    doc.descendants()
        .filter(|node| node.has_tag_name((ns::PRESENTATIONML, "sp")))
        .find(|shape| {
            shape.descendants().any(|ph| {
                ph.has_tag_name((ns::PRESENTATIONML, "ph")) && ph.attribute("type") == Some("body")
            })
        })
        .and_then(|shape| child(shape, ns::PRESENTATIONML, "txBody"))
}

pub(super) fn read_notes(zip: &mut zip::ZipArchive<File>, target: &str) -> Result<Option<String>> {
    let mut input = String::new();
    zip.by_name(target)
        .map_err(|e| invalid(e.to_string()))?
        .read_to_string(&mut input)
        .map_err(|e| invalid(format!("read notes {target}: {e}")))?;
    let doc = parse(&input)?;
    Ok(notes_body(&doc)
        .map(|body| {
            body.children()
                .filter(|p| p.has_tag_name((ns::DRAWINGML, "p")))
                .map(|p| {
                    p.descendants()
                        .filter(|t| t.has_tag_name((ns::DRAWINGML, "t")))
                        .filter_map(|t| t.text())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|text| !text.is_empty()))
}

const DRAWING_NAMESPACES: [&str; 4] = [
    ns::PRESENTATIONML,
    ns::DRAWINGML,
    ns::RELATIONSHIPS,
    ns::PPTD,
];

fn declarations() -> String {
    ["p", "a", "r", "pptd"]
        .into_iter()
        .zip(DRAWING_NAMESPACES)
        .map(|(prefix, uri)| format!(" xmlns:{prefix}=\"{uri}\""))
        .collect()
}

fn standalone(xml: &str) -> String {
    let end = xml
        .find(|c: char| c == '>' || c == '/' || c.is_whitespace())
        .expect("rendered XML starts with an element");
    format!("{}{}{}", &xml[..end], declarations(), &xml[end..])
}

fn merge_drawing(
    input: &str,
    source: Node<'_, '_>,
    previous: &str,
    edited: &str,
) -> Result<String> {
    let wrap = |xml| format!("<root{}>{xml}</root>", declarations());
    let (old_xml, new_xml) = (wrap(previous), wrap(edited));
    let old = parse(&old_xml)?;
    let new = parse(&new_xml)?;
    let before = old
        .root_element()
        .first_element_child()
        .expect("rendered drawing");
    let after = new
        .root_element()
        .first_element_child()
        .expect("rendered drawing");
    if before.tag_name() != after.tag_name() {
        return Ok(standalone(edited));
    }

    let mut changes = Vec::new();
    merge_node(source, before, after, &mut changes)?;
    let start = source.range().start;
    for (range, _) in &mut changes {
        *range = range.start - start..range.end - start;
    }
    Ok(apply(&input[source.range()], changes))
}

/// Apply only differences between two engine renderings to the native node.
/// Looking at the two renderings avoids overwriting native fields that the
/// PPTD importer approximated (for example the preset shape behind a label).
fn merge_node(
    source: Node<'_, '_>,
    before: Node<'_, '_>,
    after: Node<'_, '_>,
    changes: &mut Changes,
) -> Result<()> {
    let xml = |node: Node<'_, '_>| node.document().input_text()[node.range()].to_owned();
    if xml(before) == xml(after) {
        return Ok(());
    }
    if after.has_tag_name((ns::DRAWINGML, "t")) {
        let native = source.document().input_text();
        let value = escape(after.text().unwrap_or_default());
        if let Some(text) = source
            .first_child()
            .filter(|n| n.is_text() && n.next_sibling().is_none())
        {
            changes.push((text.range(), value));
        } else if source.first_child().is_none() {
            changes.push(insert_children(native, source, &value)?);
        } else {
            let (start, end) = (source.range().start, source.range().end);
            let open = native[start..end]
                .find('>')
                .ok_or_else(|| invalid("invalid native text"))?
                + start
                + 1;
            let close = native[open..end]
                .rfind("</")
                .ok_or_else(|| invalid("invalid native text"))?
                + open;
            changes.push((open..close, value));
        }
        return Ok(());
    }

    for attr in before.attributes() {
        let key = (attr.namespace().unwrap_or(""), attr.name());
        let old = if key.0.is_empty() {
            source.attribute_node(key.1)
        } else {
            source.attribute_node(key)
        };
        let new = if key.0.is_empty() {
            after.attribute(key.1)
        } else {
            after.attribute(key)
        };
        if let Some(old) = old.filter(|_| new != Some(attr.value())) {
            if let Some(new) = new {
                changes.push((old.range_value(), escape(new)));
            } else {
                changes.push((old.range(), String::new()));
            }
        }
    }
    let mut added_attrs = String::new();
    let mut new_relationship_prefix = None;
    for attr in after.attributes() {
        let name = attr.name();
        let present = |node: Node<'_, '_>, value: Option<&str>| {
            node.attributes().any(|other| {
                other.namespace() == attr.namespace()
                    && other.name() == name
                    && value.is_none_or(|v| other.value() == v)
            })
        };
        if present(before, Some(attr.value())) || present(source, None) {
            continue;
        }
        if attr.namespace() == Some(ns::RELATIONSHIPS) {
            let prefix = new_relationship_prefix.get_or_insert_with(|| {
                let prefix = (1..)
                    .map(|index| format!("sfRel{index}"))
                    .find(|prefix| source.lookup_namespace_uri(Some(prefix)).is_none())
                    .unwrap();
                added_attrs.push_str(&format!(" xmlns:{prefix}=\"{}\"", ns::RELATIONSHIPS));
                prefix
            });
            added_attrs.push_str(&format!(" {prefix}:{name}=\"{}\"", escape(attr.value())));
        } else if attr.namespace().is_none() {
            added_attrs.push_str(&format!(" {name}=\"{}\"", escape(attr.value())));
        }
    }
    if !added_attrs.is_empty() {
        let input = source.document().input_text();
        let start = source.range().start;
        let end = input[start..source.range().end]
            .find(|c: char| c.is_whitespace() || c == '/' || c == '>')
            .ok_or_else(|| invalid("invalid native element"))?
            + start;
        changes.push((end..end, added_attrs));
    }

    let keys: Vec<_> = after
        .children()
        .chain(before.children())
        .filter(Node::is_element)
        .map(child_key)
        .collect();
    let mut seen = HashSet::new();
    let mut appended = String::new();
    for key in keys.into_iter().filter(|key| seen.insert(*key)) {
        let matching = |node: Node<'_, '_>| node.is_element() && child_key(node) == key;
        let old: Vec<_> = before.children().filter(|&n| matching(n)).collect();
        let new: Vec<_> = after.children().filter(|&n| matching(n)).collect();
        if old
            .iter()
            .map(|&node| xml(node))
            .eq(new.iter().map(|&node| xml(node)))
        {
            continue;
        }
        let sources: Vec<_> = source.children().filter(|&n| matching(n)).collect();
        if old.len() == new.len()
            && sources.len() == new.len()
            && sources
                .iter()
                .zip(&old)
                .zip(&new)
                .all(|((s, b), a)| s.tag_name() == b.tag_name() && b.tag_name() == a.tag_name())
        {
            for ((s, b), a) in sources.into_iter().zip(old).zip(new) {
                merge_node(s, b, a, changes)?;
            }
            continue;
        }
        let payload: String = new.iter().map(|&n| standalone(&xml(n))).collect();
        if let Some(&first) = sources.first() {
            changes.push((first.range(), payload));
            changes.extend(sources[1..].iter().map(|n| (n.range(), String::new())));
        } else if let Some(next) = new.last().and_then(|n| {
            n.next_siblings()
                .skip(1)
                .filter(Node::is_element)
                .find_map(|next| {
                    source
                        .children()
                        .filter(Node::is_element)
                        .find(|&s| child_key(s) == child_key(next))
                })
        }) {
            let start = next.range().start;
            changes.push((start..start, payload));
        } else {
            appended.push_str(&payload);
        }
    }
    if !appended.is_empty() {
        changes.push(insert_children(
            source.document().input_text(),
            source,
            &appended,
        )?);
    }
    Ok(())
}

fn child_key<'a, 'i>(node: Node<'a, 'i>) -> (&'a str, &'a str) {
    let tag = node.tag_name();
    let name = tag.name();
    let namespace = tag.namespace().unwrap_or_default();
    if namespace == ns::DRAWINGML {
        let choice = match name {
            "prstGeom" | "custGeom" => "geometry",
            "noFill" | "solidFill" | "gradFill" | "blipFill" | "pattFill" | "grpFill" => "fill",
            "srgbClr" | "schemeClr" | "sysClr" | "prstClr" | "scrgbClr" | "hslClr" => "color",
            "spAutoFit" | "normAutofit" | "noAutofit" => "autofit",
            _ => name,
        };
        return (namespace, choice);
    }
    (namespace, name)
}

struct SlideMedia {
    registry: MediaRegistry,
    sources: Vec<String>,
}

impl SlideMedia {
    fn new(project: &Project) -> Self {
        Self {
            registry: MediaRegistry::new(&project.root_dir),
            sources: Vec::new(),
        }
    }

    fn context<'a>(
        &mut self,
        used: Vec<String>,
        theme: Option<&'a Theme>,
        id: u32,
    ) -> Result<RenderCtx<'a>> {
        for src in used {
            if !self.sources.contains(&src) {
                self.sources.push(src);
            }
        }
        let mut ctx = RenderCtx::new(theme);
        ctx.start_shape_ids_at(id);
        for (pos, src) in self.sources.iter().enumerate() {
            let item = self.registry.index_of(src)?;
            ctx.media.push(src.clone());
            ctx.image_sizes
                .push((src.clone(), self.registry.part(item).size));
            ctx.native_media_rids
                .insert(src.clone(), format!("rIdSlideForge{}", pos + 1));
        }
        Ok(ctx)
    }

    fn render(&mut self, element: &Element, theme: Option<&Theme>, id: u32) -> Result<String> {
        let mut element = element.clone();
        if let Some(bounds) = element.common().group_bounds {
            element.common_mut().bounds = bounds;
        }
        let used = super::writer::collect_media_from(None, std::slice::from_ref(&element), theme)?;
        let mut ctx = self.context(used, theme, id)?;
        let mut xml = Xml::new();
        render::render_element(&mut xml, &mut ctx, &element, 0)?;
        let xml = xml.into_string();
        Ok(xml
            .split_once('\n')
            .expect("XML declaration")
            .1
            .trim()
            .into())
    }

    fn background(&mut self, page: &Page, theme: Option<&Theme>) -> Result<String> {
        let Some(bg) = &page.background else {
            return Ok(String::new());
        };
        let ctx = self.context(
            super::writer::collect_media_from(Some(bg), &[], theme)?,
            theme,
            1,
        )?;
        let mut xml = Xml::new();
        xml.start("p:bg", &[]);
        xml.start("p:bgPr", &[]);
        render::bg_fill_xml(&mut xml, &ctx, theme, bg)?;
        xml.leaf("a:effectLst", &[]);
        xml.end("p:bgPr");
        xml.end("p:bg");
        let xml = xml.into_string();
        Ok(standalone(
            xml.split_once('\n').expect("XML declaration").1.trim(),
        ))
    }

    fn finish(self, parts: &mut BTreeMap<String, Vec<u8>>, slide: &str) -> Result<()> {
        let rels_path = super::import::rels_part(slide);
        let slide_xml = part(parts, slide)?;
        let doc = parse(slide_xml)?;
        let existing = if parts.contains_key(&rels_path) {
            part(parts, &rels_path)?
        } else {
            ""
        };
        let mut rels = String::new();
        let mut types = String::new();
        let mut added = Vec::new();
        for (pos, item) in self.registry.into_parts().into_iter().enumerate() {
            let id = format!("rIdSlideForge{}", pos + 1);
            if !doc
                .descendants()
                .flat_map(|n| n.attributes())
                .any(|a| a.namespace() == Some(ns::RELATIONSHIPS) && a.value() == id)
            {
                continue;
            }
            if !existing.is_empty()
                && parse(existing)?
                    .root_element()
                    .children()
                    .any(|n| n.attribute("Id") == Some(&id))
            {
                return Err(invalid(format!("native relationship ID collision: {id}")));
            }
            let (kind, mime) = match item.extension.as_str() {
                "png" => (rel_kind::IMAGE, "image/png"),
                "jpeg" | "jpg" => (rel_kind::IMAGE, "image/jpeg"),
                "gif" => (rel_kind::IMAGE, "image/gif"),
                "mp4" | "m4v" => (rel_kind::VIDEO, "video/mp4"),
                "mov" => (rel_kind::VIDEO, "video/quicktime"),
                "wav" => (rel_kind::AUDIO, "audio/x-wav"),
                "mp3" => (rel_kind::AUDIO, "audio/mpeg"),
                "m4a" => (rel_kind::AUDIO, "audio/mp4"),
                "wma" => (rel_kind::AUDIO, "audio/x-ms-wma"),
                _ => return Err(invalid("unrecognized native media type")),
            };
            let mut number = parts.len() + added.len();
            let target = loop {
                let candidate = format!("ppt/media/slideforge{number}.{}", item.extension);
                if !parts.contains_key(&candidate)
                    && !added.iter().any(|(name, _)| name == &candidate)
                {
                    break candidate;
                }
                number += 1;
            };
            rels.push_str(&format!(
                "<Relationship xmlns=\"{}\" Id=\"{id}\" Type=\"{kind}\" Target=\"/{target}\"/>",
                ns::PACKAGE_REL
            ));
            types.push_str(&format!(
                "<Override xmlns=\"{}\" PartName=\"/{target}\" ContentType=\"{mime}\"/>",
                ns::CONTENT_TYPES
            ));
            added.push((target, item.data));
        }
        if !rels.is_empty() {
            parts.entry(rels_path.clone()).or_insert_with(|| {
                format!("<Relationships xmlns=\"{}\"/>", ns::PACKAGE_REL).into_bytes()
            });
            update(parts, &rels_path, |input| {
                append_children(input, parse(input)?.root_element(), &rels)
            })?;
            update(parts, "[Content_Types].xml", |input| {
                append_children(input, parse(input)?.root_element(), &types)
            })?;
            parts.extend(added);
        }
        Ok(())
    }
}
