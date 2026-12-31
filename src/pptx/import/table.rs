use crate::pptd::table::cell_grid;
use crate::pptd::{BorderSpec, Cell, Table};

use super::{
    Alignment, BTreeMap, Fill, HorizontalAlign, ImageCrop, ImageFit, ImageFitMode, PageCtx,
    VerticalAlign, Xform, XmlEl, attr, children, color_from_fill, common, fill_and_border, first,
    line_border, px, shadow_from, text_content,
};

pub(super) fn import(
    frame: &XmlEl,
    rels: &BTreeMap<String, String>,
    ctx: &mut PageCtx<'_>,
    group: Option<&Xform>,
    name: &str,
) -> Result<Table, String> {
    let source = first(frame, "graphic")
        .and_then(|graphic| first(graphic, "graphicData"))
        .and_then(|data| first(data, "tbl"))
        .ok_or("native table is missing a:tbl")?;
    let columns = first(source, "tblGrid")
        .map(|grid| children(grid, "gridCol"))
        .ok_or("native table is missing its column grid")?;
    let rows = children(source, "tr");
    let column_widths = ratios(&columns, "w").ok_or("invalid native table column widths")?;
    let row_heights = ratios(&rows, "h").ok_or("invalid native table row heights")?;
    let x = Xform::parse(first(frame, "xfrm").ok_or("native table is missing its transform")?)
        .apply(group);
    if x.ext.0 <= 0.0 || x.ext.1 <= 0.0 || !x.ext.0.is_finite() || !x.ext.1.is_finite() {
        return Err("native table has invalid bounds".into());
    }

    let span = |cell, key| {
        attr(cell, key)
            .map_or(Ok(1_u32), str::parse)
            .map(|value| (value != 1).then_some(value))
            .map_err(|_| format!("native table has invalid {key}"))
    };
    let is_covered = |cell| {
        ["hMerge", "vMerge"]
            .into_iter()
            .any(|flag| matches!(attr(cell, flag), Some("1" | "true")))
    };
    let mut source_cells = Vec::with_capacity(rows.len());
    let mut cells = Vec::with_capacity(rows.len());
    for row in rows {
        let entries = children(row, "tc");
        if entries.len() != columns.len() {
            return Err("native table row does not match its column grid".into());
        }
        cells.push(
            entries
                .iter()
                .copied()
                .filter(|cell| !is_covered(cell))
                .map(|cell| {
                    Ok(Cell {
                        row_span: span(cell, "rowSpan")?,
                        col_span: span(cell, "gridSpan")?,
                        ..Cell::default()
                    })
                })
                .collect::<Result<Vec<_>, String>>()?,
        );
        source_cells.push(entries);
    }
    let mut table = Table {
        common: common(&x, name.to_owned()),
        column_widths,
        row_heights,
        rows: cells,
        style: None,
        pptx_table_properties: None,
        fill: None,
        shadow: None,
    };
    for (row, cells) in cell_grid(&table)?.iter().enumerate() {
        for (column, position) in cells.iter().enumerate() {
            let Some(position) = position else {
                return Err("native table has an unclaimed merged cell".into());
            };
            let cell = source_cells[row][column];
            let merged = |flag| matches!(attr(cell, flag), Some("1" | "true"));
            if merged("hMerge") != (position.column != column)
                || merged("vMerge") != (position.row != row)
            {
                return Err("native table merge flags do not match its grid".into());
            }
        }
    }

    let props = first(source, "tblPr");
    if let Some(props) = props {
        let mut style = props.clone();
        style
            .attributes
            .retain(|key, _| super::super::table::STYLE_FLAGS.contains(&key.as_str()));
        style.children.retain(|node| {
            node.as_element()
                .is_some_and(|el| matches!(el.name.as_str(), "tableStyle" | "tableStyleId"))
        });
        if ctx.has_default_table_style || !style.attributes.is_empty() || !style.children.is_empty()
        {
            table.pptx_table_properties =
                Some(super::super::xml::fragment(&style).map_err(|err| err.to_string())?);
        }
    }
    if table.pptx_table_properties.is_none() && ctx.has_default_table_style {
        let namespace = super::super::opc::ns::DRAWINGML;
        table.pptx_table_properties = Some(format!(r#"<a:tblPr xmlns:a="{namespace}"/>"#));
    }
    let native_style = table.pptx_table_properties.is_some();
    table.common.element_id = ctx.unique_id(name, "table");
    table.fill = props.and_then(|props| import_fill(props, rels, ctx, name));
    table.shadow = shadow_from(props, ctx.slots);
    for (row, inputs) in source_cells.iter().enumerate() {
        let mut origins = table.rows[row].iter_mut();
        for (column, input) in inputs.iter().copied().enumerate() {
            if is_covered(input) {
                continue;
            }
            let cell = origins.next().expect("one cell per validated merge origin");
            let bottom = row + cell.row_span.unwrap_or(1) as usize - 1;
            let right = column + cell.col_span.unwrap_or(1) as usize - 1;
            let props = first(input, "tcPr");
            let insets = [("marT", 3.6), ("marR", 7.2), ("marB", 3.6), ("marL", 7.2)].map(
                |(key, default)| {
                    props
                        .and_then(|props| attr(props, key))
                        .and_then(|value| value.parse::<i64>().ok())
                        .map_or(default, |value| px(value as f64))
                },
            );
            cell.cell_insets = (insets != [0.0; 4]).then_some(insets);
            cell.fill = props.and_then(|props| import_fill(props, rels, ctx, name));
            let borders = [
                ("lnT", source_cells[row][column]),
                ("lnR", source_cells[row][right]),
                ("lnB", source_cells[bottom][column]),
                ("lnL", source_cells[row][column]),
            ];
            let borders = borders.map(|(tag, edge)| {
                // Some producers append a second line when clearing a border.
                props
                    .and_then(|p| children(p, tag).pop())
                    .or_else(|| first(edge, "tcPr").and_then(|p| children(p, tag).pop()))
            });
            if native_style {
                cell.pptx_no_fill = props.is_some_and(|p| first(p, "noFill").is_some());
                let inherited = borders.map(|border| border.is_none());
                cell.pptx_inherited_borders =
                    inherited.iter().any(|&side| side).then_some(inherited);
            }
            cell.border =
                Some(BorderSpec::Clockwise(borders.map(|border| {
                    border.and_then(|line| line_border(line, ctx.slots))
                })));
            import_text(input, props, cell, ctx, native_style);
        }
    }
    Ok(table)
}

fn ratios(entries: &[&XmlEl], key: &str) -> Option<Vec<f64>> {
    let sizes = entries
        .iter()
        .map(|entry| {
            attr(entry, key)?
                .parse::<f64>()
                .ok()
                .filter(|size| size.is_finite() && *size > 0.0)
        })
        .collect::<Option<Vec<_>>>()?;
    let total: f64 = sizes.iter().sum();
    (total.is_finite() && total > 0.0).then(|| sizes.into_iter().map(|size| size / total).collect())
}

fn import_text(
    input: &XmlEl,
    props: Option<&XmlEl>,
    cell: &mut Cell,
    ctx: &PageCtx<'_>,
    native_style: bool,
) {
    let vertical = match props.and_then(|p| attr(p, "anchor")) {
        Some("ctr") => VerticalAlign::Middle,
        Some("b") => VerticalAlign::Bottom,
        _ => VerticalAlign::Top,
    };
    let mut horizontal = HorizontalAlign::Left;
    if let Some(body) = first(input, "txBody") {
        if let Some(content) = text_content(body, ctx.slots, ctx, true, native_style) {
            horizontal = content.align.map_or(horizontal, |align| align.horizontal);
            cell.text = Some(content.text);
            cell.font_size = content.font_size;
            cell.font_family = content.font_family;
            cell.color = content.color;
            cell.bold = content.bold;
            cell.italic = content.italic;
            cell.line_height = content.line_height;
            cell.line_height_px = content.line_height_px;

            let paragraph = first(body, "p");
            let run = paragraph
                .and_then(|p| first(p, "r"))
                .and_then(|r| first(r, "rPr"));
            cell.letter_spacing = run.and_then(|r| attr(r, "spc")).and_then(hundredths);
            cell.background_color = run
                .and_then(|r| first(r, "highlight"))
                .and_then(|highlight| color_from_fill(highlight, ctx.slots));
        }
    }
    cell.align = Some(Alignment {
        horizontal,
        vertical,
    });
}

fn hundredths(value: &str) -> Option<f64> {
    value
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .map(|n| n / 100.0)
}

fn import_fill(
    props: &XmlEl,
    rels: &BTreeMap<String, String>,
    ctx: &mut PageCtx<'_>,
    name: &str,
) -> Option<Fill> {
    let Some(fill) = first(props, "blipFill") else {
        return fill_and_border(props, ctx.slots);
    };
    let target = first(fill, "blip")
        .and_then(|blip| attr(blip, "embed"))
        .and_then(|id| rels.get(id));
    let Some(part) = target else {
        ctx.skip(name, "table image fill missing its embedded image");
        return None;
    };
    let basename = part.rsplit('/').next().unwrap_or_default();
    let ext = basename
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg") {
        ctx.skip(
            name,
            format!("table image fill format .{ext} is unsupported"),
        );
        return None;
    }
    let basename = ctx
        .media
        .entry(part.clone())
        .or_insert_with(|| basename.to_owned());
    let crop = first(fill, "srcRect").map(|rect| {
        let read = |key| attr(rect, key).and_then(percentage);
        ImageCrop {
            left: read("l"),
            top: read("t"),
            right: read("r"),
            bottom: read("b"),
        }
    });
    let opacity = first(fill, "blip")
        .and_then(|b| first(b, "alphaModFix"))
        .and_then(|a| attr(a, "amt"))
        .and_then(percentage);
    Some(Fill::Image {
        src: format!("media/{basename}"),
        fit: Some(ImageFit {
            mode: ImageFitMode::Fill,
        }),
        crop,
        opacity,
    })
}

fn percentage(value: &str) -> Option<f64> {
    if let Some(percent) = value.strip_suffix('%') {
        return hundredths(percent);
    }
    value
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .map(|n| n / 100000.0)
}
