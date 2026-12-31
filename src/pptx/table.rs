//! Native DrawingML tables and PPTD cell style resolution.

use crate::pptd::table::cell_grid;
use crate::pptd::{
    Border, BorderSpec, Cell, CellStyle, Color, Fill, HorizontalAlign, LineStyle, Table,
    TableStyleConfig, TableStyleRef, TextStyleConfig, Theme, VerticalAlign,
};
use crate::{Error, Result};

use super::opc::ns;
use super::render::{self, EffTextStyle, RenderCtx, emu};
use super::xml::{Xml, fragment, parse_fragment};

pub(super) const TABLE_URI: &str = "http://schemas.openxmlformats.org/drawingml/2006/table";
pub(super) const STYLE_FLAGS: [&str; 7] = [
    "rtl", "firstRow", "lastRow", "firstCol", "lastCol", "bandRow", "bandCol",
];

fn table_style<'a>(table: &'a Table, theme: Option<&'a Theme>) -> Option<&'a TableStyleConfig> {
    match table.style.as_ref() {
        Some(TableStyleRef::Inline(style)) => Some(style),
        Some(TableStyleRef::Ref(key)) => theme?.table_styles.get(key.trim_start_matches('$')),
        None => None,
    }
}

/// Positional styles, ordered from highest to lowest priority.
fn position_styles<'a>(
    table: &Table,
    style: Option<&'a TableStyleConfig>,
    row: usize,
    column: usize,
) -> impl Iterator<Item = &'a CellStyle> + use<'a> {
    let styles = style.map(|style| {
        let first_row = style.first_row_style.as_ref().filter(|_| row == 0);
        let last_row = style
            .last_row_style
            .as_ref()
            .filter(|_| row + 1 == table.rows.len());
        let first_column = style.first_column_style.as_ref().filter(|_| column == 0);
        let last_column = style
            .last_column_style
            .as_ref()
            .filter(|_| column + 1 == table.column_widths.len());
        let body = if row > 0 && row + 1 < table.rows.len() && !style.body_styles.is_empty() {
            Some(&style.body_styles[(row - 1) % style.body_styles.len()])
        } else {
            None
        };
        let baseline = style.cell_style.as_ref();
        if style.row_over_column.unwrap_or(true) {
            [
                first_row,
                last_row,
                first_column,
                last_column,
                body,
                baseline,
            ]
        } else {
            [
                first_column,
                last_column,
                first_row,
                last_row,
                body,
                baseline,
            ]
        }
    });
    styles.into_iter().flatten().flatten()
}

fn cell_fill<'a>(
    cell: &'a Cell,
    mut styles: impl Iterator<Item = &'a CellStyle>,
) -> Option<&'a Fill> {
    cell.fill
        .as_ref()
        .or_else(|| styles.find_map(|style| style.fill.as_ref()))
}

pub(super) fn collect_images(
    table: &Table,
    theme: Option<&Theme>,
    mut add: impl FnMut(&str),
) -> Result<()> {
    if let Some(Fill::Image { src, .. }) = &table.fill {
        add(src);
    }
    let style = table_style(table, theme);
    let grid = cell_grid(table).map_err(|reason| table_error(table, reason))?;
    let empty = Cell::default();
    for (row, cells) in grid.iter().enumerate() {
        for (column, entry) in cells.iter().enumerate() {
            let cell = match entry {
                Some(entry) if entry.row == row && entry.column == column => entry.cell,
                Some(_) => continue,
                None => &empty,
            };
            if let Some(Fill::Image { src, .. }) =
                cell_fill(cell, position_styles(table, style, row, column))
            {
                add(src);
            }
        }
    }
    Ok(())
}

fn table_error(table: &Table, reason: String) -> Error {
    Error::Invalid(format!("table `{}` {reason}", table.common.element_id))
}

/// Round cumulative edges so grid sizes sum to the frame's exact EMU size.
fn grid_edges(size: f64, ratios: &[f64]) -> Vec<i64> {
    let sum: f64 = ratios.iter().sum();
    let mut edge = 0.0;
    std::iter::once(0)
        .chain(ratios.iter().map(|ratio| {
            edge += ratio;
            emu(size * (edge / sum))
        }))
        .collect()
}

pub(super) fn render_table(xml: &mut Xml, ctx: &mut RenderCtx<'_>, table: &Table) -> Result<()> {
    let grid = cell_grid(table).map_err(|reason| table_error(table, reason))?;
    let bounds = table.common.bounds;
    let columns = grid_edges(bounds.width, &table.column_widths);
    let rows = grid_edges(bounds.height, &table.row_heights);
    let style = table_style(table, ctx.theme);
    let id = ctx.next_id().to_string();

    xml.start("p:graphicFrame", &[]);
    xml.start("p:nvGraphicFramePr", &[]);
    xml.leaf(
        "p:cNvPr",
        &[("id", &id), ("name", &table.common.element_id)],
    );
    xml.leaf("p:cNvGraphicFramePr", &[]);
    xml.leaf("p:nvPr", &[]);
    xml.end("p:nvGraphicFramePr");
    xml.start("p:xfrm", &[]);
    xml.leaf(
        "a:off",
        &[
            ("x", &emu(bounds.x).to_string()),
            ("y", &emu(bounds.y).to_string()),
        ],
    );
    xml.leaf(
        "a:ext",
        &[
            ("cx", &emu(bounds.width).to_string()),
            ("cy", &emu(bounds.height).to_string()),
        ],
    );
    xml.end("p:xfrm");

    xml.start("a:graphic", &[]);
    xml.start("a:graphicData", &[("uri", TABLE_URI)]);
    xml.start("a:tbl", &[]);
    let source_style = table
        .pptx_table_properties
        .as_deref()
        .map(|xml| parse_fragment(xml, ns::DRAWINGML, "tblPr"))
        .transpose()?;
    let native_style = source_style.is_some();
    let attrs = source_style
        .iter()
        .flat_map(|props| {
            STYLE_FLAGS
                .iter()
                .filter_map(|&key| props.attributes.get(key).map(|value| (key, value.as_str())))
        })
        .collect::<Vec<_>>();
    xml.start("a:tblPr", &attrs);
    if let Some(fill) = &table.fill {
        render_fill(xml, ctx, fill, (bounds.width, bounds.height))?;
    }
    if let Some(shadow) = &table.shadow {
        render::shadow_xml(xml, ctx.theme, shadow)?;
    }
    if let Some(style) = source_style.as_ref().and_then(|props| {
        props
            .get_child("tableStyle")
            .or_else(|| props.get_child("tableStyleId"))
    }) {
        xml.append_fragment(&fragment(style)?);
    }
    xml.end("a:tblPr");
    xml.start("a:tblGrid", &[]);
    for edges in columns.windows(2) {
        xml.leaf("a:gridCol", &[("w", &(edges[1] - edges[0]).to_string())]);
    }
    xml.end("a:tblGrid");

    let empty = Cell::default();
    for (row, cells) in grid.iter().enumerate() {
        xml.start("a:tr", &[("h", &(rows[row + 1] - rows[row]).to_string())]);
        for (column, entry) in cells.iter().enumerate() {
            let (cell, top, left, row_span, column_span) =
                entry.map_or((&empty, row, column, 1, 1), |entry| {
                    (
                        entry.cell,
                        entry.row,
                        entry.column,
                        entry.row_span,
                        entry.column_span,
                    )
                });
            let size = (
                (columns[left + column_span] - columns[left]) as f64 / 12700.0,
                (rows[top + row_span] - rows[top]) as f64 / 12700.0,
            );
            let row_span_value = row_span.to_string();
            let column_span_value = column_span.to_string();
            let mut attrs = Vec::new();
            if row == top && row_span > 1 {
                attrs.push(("rowSpan", row_span_value.as_str()));
            }
            if column == left && column_span > 1 {
                attrs.push(("gridSpan", column_span_value.as_str()));
            }
            if column != left {
                attrs.push(("hMerge", "1"));
            }
            if row != top {
                attrs.push(("vMerge", "1"));
            }
            xml.start("a:tc", &attrs);

            let styles = || position_styles(table, style, top, left);
            let alignment = cell
                .align
                .or_else(|| styles().find_map(|style| style.align))
                .unwrap_or_else(|| (HorizontalAlign::Center, VerticalAlign::Middle).into());
            if row == top && column == left {
                let text_style = resolved_text(cell, ctx.theme, styles(), native_style);
                let effective = EffTextStyle {
                    color: text_style.color.clone(),
                    font_size: text_style
                        .font_size
                        .or_else(|| (!native_style).then(|| (size.1 * 0.5).clamp(1.0, 18.0))),
                    font_family: text_style.font_family.clone(),
                    bold: text_style.bold,
                    italic: text_style.italic,
                    line_height: text_style.line_height,
                    line_height_px: text_style.line_height_px,
                    align: Some(alignment),
                    inherit_native_text_style: native_style,
                    ..Default::default()
                };
                render::table_text(
                    xml,
                    ctx.theme,
                    cell.text.as_deref().unwrap_or(""),
                    &effective,
                    &text_style,
                );
            } else {
                xml.start("a:txBody", &[]);
                xml.leaf("a:bodyPr", &[]);
                xml.leaf("a:lstStyle", &[]);
                xml.leaf("a:p", &[]);
                xml.end("a:txBody");
            }

            let anchor = match alignment.vertical {
                VerticalAlign::Top => "t",
                VerticalAlign::Middle => "ctr",
                VerticalAlign::Bottom => "b",
            };
            let [top_inset, right_inset, bottom_inset, left_inset] = cell
                .cell_insets
                .unwrap_or_default()
                .map(|inset| emu(inset).to_string());
            xml.start(
                "a:tcPr",
                &[
                    ("anchor", anchor),
                    ("marL", &left_inset),
                    ("marR", &right_inset),
                    ("marT", &top_inset),
                    ("marB", &bottom_inset),
                ],
            );
            let border = cell
                .border
                .as_ref()
                .or_else(|| styles().find_map(|style| style.border.as_ref()));
            let is_origin = row == top && column == left;
            render_borders(
                xml,
                ctx.theme,
                border,
                cell.pptx_inherited_borders.unwrap_or_default(),
                if is_origin {
                    [true; 4]
                } else {
                    [
                        row == top,
                        column + 1 == left + column_span,
                        row + 1 == top + row_span,
                        column == left,
                    ]
                },
            )?;
            if row == top && column == left {
                match cell_fill(cell, styles()) {
                    Some(fill) => render_fill(xml, ctx, fill, size)?,
                    None if !native_style || cell.pptx_no_fill => xml.leaf("a:noFill", &[]),
                    None => {}
                }
            }
            xml.end("a:tcPr");
            xml.end("a:tc");
        }
        xml.end("a:tr");
    }
    xml.end("a:tbl");
    xml.end("a:graphicData");
    xml.end("a:graphic");
    xml.end("p:graphicFrame");
    Ok(())
}

fn resolved_text<'a>(
    cell: &Cell,
    theme: Option<&Theme>,
    styles: impl Iterator<Item = &'a CellStyle>,
    native_style: bool,
) -> TextStyleConfig {
    let mut text = TextStyleConfig {
        color: cell.color.clone(),
        font_size: cell.font_size,
        font_family: cell.font_family.clone(),
        bold: cell.bold,
        italic: cell.italic,
        background_color: cell.background_color.clone(),
        line_height: cell.line_height,
        line_height_px: cell.line_height_px,
        letter_spacing: cell.letter_spacing,
        margin_top: cell.margin_top,
    };
    let named = cell
        .text_style
        .as_deref()
        .and_then(|key| theme?.text_styles.get(key.trim_start_matches('$')));
    for base in named.into_iter().chain(styles.map(|style| &style.text)) {
        text.color = text.color.or_else(|| base.color.clone());
        text.font_size = text.font_size.or(base.font_size);
        text.font_family = text.font_family.or_else(|| base.font_family.clone());
        text.bold = text.bold.or(base.bold);
        text.italic = text.italic.or(base.italic);
        text.background_color = text
            .background_color
            .or_else(|| base.background_color.clone());
        if text.line_height.is_none() && text.line_height_px.is_none() {
            text.line_height = base.line_height;
            text.line_height_px = base.line_height_px;
        }
        text.letter_spacing = text.letter_spacing.or(base.letter_spacing);
        text.margin_top = text.margin_top.or(base.margin_top);
    }
    if !native_style && text.line_height.is_none() && text.line_height_px.is_none() {
        text.line_height = Some(1.0);
    }
    text
}

fn render_borders(
    xml: &mut Xml,
    theme: Option<&Theme>,
    border: Option<&BorderSpec>,
    inherited: [bool; 4],
    exterior: [bool; 4],
) -> Result<()> {
    let default = Border::default();
    let sides = match border {
        None => [Some(&default); 4],
        Some(BorderSpec::Clear) => [None; 4],
        Some(BorderSpec::Uniform(border)) => [Some(border); 4],
        Some(BorderSpec::VerticalHorizontal([vertical, horizontal])) => [
            vertical.as_ref(),
            horizontal.as_ref(),
            vertical.as_ref(),
            horizontal.as_ref(),
        ],
        Some(BorderSpec::Clockwise(sides)) => sides.each_ref().map(Option::as_ref),
    };
    // DrawingML's mandated order is left, right, top, bottom.
    for (tag, side) in [("a:lnL", 3), ("a:lnR", 1), ("a:lnT", 0), ("a:lnB", 2)] {
        if exterior[side] && inherited[side] && sides[side].is_none() {
            continue;
        }
        if let Some(border) =
            sides[side].filter(|border| exterior[side] && border.width != Some(0.0))
        {
            let mut border = border.clone();
            border.style.get_or_insert(LineStyle::Solid);
            border.width.get_or_insert(1.0);
            if border.gradient.is_none() {
                border.color.get_or_insert_with(|| Color("#000000".into()));
            }
            render::line_properties_xml(xml, theme, tag, &border)?;
        } else {
            xml.start(tag, &[]);
            xml.leaf("a:noFill", &[]);
            xml.end(tag);
        }
    }
    Ok(())
}

fn render_fill(xml: &mut Xml, ctx: &RenderCtx<'_>, fill: &Fill, size: (f64, f64)) -> Result<()> {
    let Fill::Image {
        src,
        fit,
        crop,
        opacity,
    } = fill
    else {
        return render::fill_xml(xml, ctx.theme, fill, None);
    };
    let rid = ctx
        .media_rid(src)
        .ok_or_else(|| Error::Invalid(format!("unregistered table image `{src}`")))?;
    xml.start("a:blipFill", &[]);
    xml.start("a:blip", &[("r:embed", &rid)]);
    if let Some(opacity) = opacity {
        let amount = (opacity.clamp(0.0, 1.0) * 100000.0).round().to_string();
        xml.leaf("a:alphaModFix", &[("amt", &amount)]);
    }
    xml.end("a:blip");
    render::src_rect_xml(xml, size, *fit, *crop, ctx.image_size(src));
    xml.start("a:stretch", &[]);
    xml.leaf("a:fillRect", &[]);
    xml.end("a:stretch");
    xml.end("a:blipFill");
    Ok(())
}
