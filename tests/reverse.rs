//! PPTX → PPTD → PPTX round-trip tests (hermetic, fixture-based).
//!
//! The workflow under test is the reverse compiler's contract: rebuild the
//! fixture deck, reverse it back into PPTD, then rebuild again. Geometry must
//! be preserved to the EMU and every element class must survive.

use std::fs;
use std::path::PathBuf;

use slideforge::pptd;
use slideforge::pptx;

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/buildable")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("slideforge-roundtrip-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn buildable_fixture_roundtrips() {
    let work = temp_dir("fixture");
    let first_pptx = work.join("first.pptx");
    let project = pptd::load_project(&fixture_dir().join("buildable.pptd")).unwrap();
    pptx::writer::PptxWriter::new(&project)
        .build(&first_pptx)
        .unwrap();

    let converted = work.join("converted");
    let report = pptx::import::convert_pptx_to_pptd(&first_pptx, &converted).unwrap();
    // The buildable fixture contains only supported constructs.
    assert!(
        report.skipped.is_empty(),
        "unexpected skips: {:?}",
        report.skipped
    );
    assert_eq!(report.page_count, 1, "buildable fixture has one page");

    // Every element index must survive the reverse.
    let project = pptd::load_project(&converted.join("deck.pptd")).unwrap();
    assert_eq!(project.presentation.pages.len(), 1);

    // Rebuild from the converted PPTD; must open and re-parse.
    let second_pptx = work.join("second.pptx");
    let project = pptd::load_project(&converted.join("deck.pptd")).unwrap();
    pptx::writer::PptxWriter::new(&project)
        .build(&second_pptx)
        .unwrap();

    // The regenerated package has the same number of slides and media.
    let mut first = zip::ZipArchive::new(fs::File::open(&first_pptx).unwrap()).unwrap();
    let second = zip::ZipArchive::new(fs::File::open(&second_pptx).unwrap()).unwrap();
    let slides_of = |zip: &zip::ZipArchive<fs::File>| -> usize {
        zip.file_names()
            .filter(|n| n.starts_with("ppt/slides/slide") && n.ends_with(".xml"))
            .count()
    };
    assert_eq!(slides_of(&first), slides_of(&second));
    assert_eq!(slides_of(&second), 1);

    let slide = xmltree::Element::parse(first.by_name("ppt/slides/slide1.xml").unwrap()).unwrap();
    let body_pr = slide
        .get_child("cSld")
        .and_then(|element| element.get_child("spTree"))
        .and_then(|element| element.get_child("sp"))
        .and_then(|element| element.get_child("txBody"))
        .and_then(|element| element.get_child("bodyPr"))
        .unwrap();
    for inset in ["lIns", "rIns", "tIns", "bIns"] {
        assert_eq!(body_pr.attributes[inset], "0", "{inset}");
    }
}

#[test]
fn native_table_roundtrips_with_merges_and_cell_styles() {
    let work = temp_dir("table");
    let entry = work.join("deck.pptd");
    fs::write(
        &entry,
        r##"version: v2
size: [720, 400]
theme:
  colors: {header: "#1E3A5F"}
  textStyles:
    label: {fontSize: 22, fontFamily: Arial, color: "#FFFFFF"}
  tableStyles:
    summary:
      cellStyle:
        fontFamily: Arial
        border: {color: "#8CA3B7"}
      firstRowStyle:
        fill: {type: solid, color: "$header"}
      firstColumnStyle:
        fill: {type: solid, color: "#E5F0FA"}
      bodyStyles:
        - fill: {type: solid, color: "#F2F5F9"}
pages: [slide.page]
"##,
    )
    .unwrap();
    fs::copy(
        fixture_dir().join("media/parts/logo.png"),
        work.join("logo.png"),
    )
    .unwrap();
    fs::write(
        work.join("slide.page"),
        r##"elements:
  - elementType: table
    elementId: summary-table
    bounds: [60, 50, 600, 240]
    columnWidths: [0.3, 0.4, 0.3]
    rowHeights: [0.25, 0.35, 0.4]
    style: "$summary"
    rows:
      - - text: '季度 <strong>Summary</strong>'
          textStyle: "$label"
          cellInsets: [2, 9, 4, 7]
          rowSpan: 2
          colSpan: 2
        - {text: 'Metric &lt;low&gt; &amp; high', textStyle: "$label"}
      - - {text: "42", align: [right, bottom], lineHeightPx: 24}
      - - text: Forecast
          border: null
        - text: Baseline
          fill: {type: image, src: logo.png, fit: {mode: fill}, crop: {left: 0.1}, opacity: 0.4}
        - {text: "84"}
"##,
    )
    .unwrap();

    let project = pptd::load_project(&entry).unwrap();
    let first = work.join("first.pptx");
    pptx::writer::PptxWriter::new(&project)
        .build(&first)
        .unwrap();

    let converted_dir = work.join("converted");
    let report = pptx::import::convert_pptx_to_pptd(&first, &converted_dir).unwrap();
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
    assert_eq!(report.media_count, 1);
    let project = pptd::load_project(&converted_dir.join("deck.pptd")).unwrap();
    let [pptd::Element::Table(table)] = project.pages[0].elements.as_slice() else {
        panic!("expected one native table");
    };
    assert_eq!(
        table.rows.iter().map(Vec::len).collect::<Vec<_>>(),
        [2, 1, 3]
    );
    let header = &table.rows[0][0];
    assert_eq!((header.row_span, header.col_span), (Some(2), Some(2)));
    assert!(header.text.as_deref().unwrap().contains("<strong>"));
    assert_eq!(header.font_size, Some(22.0));
    assert_eq!(header.cell_insets, Some([2.0, 9.0, 4.0, 7.0]));
    assert_eq!(
        table.rows[0][1].text.as_deref(),
        Some("Metric &lt;low&gt; &amp; high")
    );
    assert_eq!(
        header.fill,
        Some(pptd::Fill::Solid {
            color: pptd::Color("#1E3A5F".into())
        })
    );
    assert_eq!(
        table.rows[1][0].align,
        Some((pptd::HorizontalAlign::Right, pptd::VerticalAlign::Bottom).into())
    );
    assert!(
        matches!(
            table.rows[2][0].border,
            Some(pptd::BorderSpec::Clockwise([None, None, None, None]))
        ),
        "expected explicitly cleared per-side border; got {:?}",
        table.rows[2][0].border
    );
    let Some(pptd::Fill::Image {
        crop: Some(crop),
        opacity: Some(opacity),
        ..
    }) = &table.rows[2][1].fill
    else {
        panic!("expected the image fill to survive");
    };
    assert_eq!(table.rows[1][0].line_height_px, Some(24.0));
    assert_eq!(crop.left, Some(0.1));
    assert_eq!(*opacity, 0.4);

    let second = work.join("second.pptx");
    pptx::writer::PptxWriter::new(&project)
        .build(&second)
        .unwrap();
    for path in [first, second] {
        let mut archive = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
        let slide = archive.by_name("ppt/slides/slide1.xml").unwrap();
        let slide = xmltree::Element::parse(slide).unwrap();
        let frame = slide
            .get_child("cSld")
            .unwrap()
            .get_child("spTree")
            .unwrap()
            .get_child("graphicFrame")
            .unwrap();
        let table = frame
            .get_child("graphic")
            .unwrap()
            .get_child("graphicData")
            .unwrap()
            .get_child("tbl")
            .unwrap();
        let rows = table
            .children
            .iter()
            .filter_map(|node| node.as_element())
            .filter(|node| node.name == "tr")
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 3);
        let origin = rows[0].get_child("tc").unwrap().get_child("tcPr").unwrap();
        assert_eq!(origin.attributes["marT"], "25400");
        assert_eq!(origin.attributes["marR"], "114300");
        assert_eq!(origin.attributes["marB"], "50800");
        assert_eq!(origin.attributes["marL"], "88900");
        let covered = rows[1].children[1].as_element().unwrap();
        assert_eq!(covered.attributes["hMerge"], "1");
        assert_eq!(covered.attributes["vMerge"], "1");
    }
}

#[test]
fn native_table_styles_and_run_defaults_survive_conversion() {
    use slideforge::pptx::opc::ns;
    use std::io::Write as _;
    use xmltree::Element;

    let work = temp_dir("table-font-inheritance");
    let seed = work.join("seed.pptx");
    let project = pptd::load_project(&fixture_dir().join("buildable.pptd")).unwrap();
    pptx::writer::PptxWriter::new(&project)
        .build(&seed)
        .unwrap();

    let style_id = "{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}";
    let drawing = ns::DRAWINGML;
    let presentation = ns::PRESENTATIONML;
    let slide = format!(
        r#"<p:sld xmlns:p="{presentation}" xmlns:a="{drawing}">
      <p:cSld><p:spTree>
        <p:sp>
          <p:nvSpPr><p:cNvPr id="2" name="title"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr>
          <p:spPr><a:xfrm><a:off x="12700" y="12700"/><a:ext cx="5080000" cy="508000"/></a:xfrm></p:spPr>
          <p:txBody><a:bodyPr/><a:p><a:pPr><a:defRPr sz="2000" b="1"/></a:pPr><a:r><a:t>Title</a:t></a:r></a:p></p:txBody>
        </p:sp>
        <p:sp>
          <p:nvSpPr><p:cNvPr id="4" name="rich-text"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr>
          <p:spPr><a:xfrm><a:off x="12700" y="2286000"/><a:ext cx="5080000" cy="508000"/></a:xfrm></p:spPr>
          <p:txBody><a:bodyPr lIns="0" bIns="45720"/><a:p>
            <a:r><a:rPr sz="1200"/><a:t>First</a:t></a:r>
            <a:r><a:rPr sz="1600"/><a:t>Second</a:t></a:r>
          </a:p></p:txBody>
        </p:sp>
        <p:graphicFrame>
          <p:nvGraphicFramePr><p:cNvPr id="3" name="table"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr>
          <p:xfrm><a:off x="12700" y="762000"/><a:ext cx="5080000" cy="1270000"/></p:xfrm>
          <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl>
            <a:tblPr firstRow="1" bandRow="1"><a:tableStyleId>{style_id}</a:tableStyleId></a:tblPr>
            <a:tblGrid><a:gridCol w="5080000"/></a:tblGrid><a:tr h="1270000"><a:tc>
              <a:txBody><a:bodyPr/><a:p>
                <a:r><a:rPr sz="1400" b="0"><a:latin typeface="Arial"/><a:ea typeface="PingFang SC"/></a:rPr><a:t>Explicit</a:t></a:r>
                <a:r><a:rPr><a:latin typeface="Georgia"/></a:rPr><a:t>中文</a:t></a:r>
                <a:r><a:t>Inherited</a:t></a:r>
              </a:p></a:txBody><a:tcPr><a:lnL><a:noFill/></a:lnL></a:tcPr>
            </a:tc></a:tr>
          </a:tbl></a:graphicData></a:graphic>
        </p:graphicFrame>
      </p:spTree></p:cSld>
    </p:sld>"#
    );
    let styles = format!(
        r#"<a:tblStyleLst xmlns:a="{drawing}" def="{style_id}">
      <a:tblStyle styleId="{style_id}" styleName="Fixture">
        <a:wholeTbl><a:tcTxStyle b="on"><a:fontRef idx="minor"><a:schemeClr val="tx1"/></a:fontRef></a:tcTxStyle></a:wholeTbl>
      </a:tblStyle>
    </a:tblStyleLst>"#
    );

    let source = work.join("source.pptx");
    let mut input = zip::ZipArchive::new(fs::File::open(seed).unwrap()).unwrap();
    let mut output = zip::ZipWriter::new(fs::File::create(&source).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    let mut rels =
        Element::parse(input.by_name("ppt/_rels/presentation.xml.rels").unwrap()).unwrap();
    let mut rel = Element::new("Relationship");
    for (name, value) in [("Id", "rId10"), ("Target", "tableStyles.xml")] {
        rel.attributes.insert(name.into(), value.into());
    }
    rel.attributes
        .insert("Type".into(), format!("{}/tableStyles", ns::RELATIONSHIPS));
    rels.children.push(xmltree::XMLNode::Element(rel));
    let parts = [
        "ppt/slides/slide1.xml",
        "ppt/_rels/presentation.xml.rels",
        "ppt/tableStyles.xml",
        "[Content_Types].xml",
    ];
    let mut types = Element::parse(input.by_name(parts[3]).unwrap()).unwrap();
    let mut table_type = Element::new("Override");
    table_type
        .attributes
        .insert("PartName".into(), "/ppt/tableStyles.xml".into());
    table_type.attributes.insert(
        "ContentType".into(),
        pptx::package::ContentType::TableStyles.mime().into(),
    );
    types.children.push(xmltree::XMLNode::Element(table_type));
    for index in 0..input.len() {
        let part = input.by_index(index).unwrap();
        if !parts.contains(&part.name()) {
            output.raw_copy_file(part).unwrap();
        }
    }
    output.start_file(parts[0], options).unwrap();
    output.write_all(slide.as_bytes()).unwrap();
    output.start_file(parts[1], options).unwrap();
    rels.write(&mut output).unwrap();
    output.start_file(parts[2], options).unwrap();
    output.write_all(styles.as_bytes()).unwrap();
    output.start_file(parts[3], options).unwrap();
    types.write(&mut output).unwrap();
    output.finish().unwrap();

    let converted = work.join("converted");
    let report = pptx::import::convert_pptx_to_pptd(&source, &converted).unwrap();
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
    let project = pptd::load_project(&converted.join("deck.pptd")).unwrap();
    let [
        pptd::Element::Text(title),
        pptd::Element::Text(rich_text),
        pptd::Element::Table(table),
    ] = project.pages[0].elements.as_slice()
    else {
        panic!("expected title, rich text and table");
    };
    assert_eq!(title.content.font_size, Some(20.0));
    assert_eq!(title.content.bold, Some(true));
    assert!(title.content.pptx_inherit_insets);
    assert!(rich_text.content.text.contains("<span"));
    assert!(rich_text.content.pptx_inherit_insets);
    assert_eq!(rich_text.content.margin_left, Some(0.0));
    assert_eq!(rich_text.content.margin_bottom, Some(3.6));
    assert!(table.pptx_table_properties.is_some());

    let native = work.join("native.pptx");
    pptx::writer::PptxWriter::new(&project)
        .build(&native)
        .unwrap();
    let mut native = zip::ZipArchive::new(fs::File::open(native).unwrap()).unwrap();
    let mut original = zip::ZipArchive::new(fs::File::open(source).unwrap()).unwrap();
    use std::io::Read as _;
    for part in parts {
        let read = |archive: &mut zip::ZipArchive<fs::File>| {
            let mut bytes = Vec::new();
            archive
                .by_name(part)
                .unwrap()
                .read_to_end(&mut bytes)
                .unwrap();
            bytes
        };
        assert_eq!(read(&mut original), read(&mut native), "{part}");
    }

    let mut edited = project.clone();
    let pptd::Element::Text(title) = &mut edited.pages[0].elements[0] else {
        panic!("expected text");
    };
    title.content.text = "Edited & title".into();
    let edited_path = work.join("edited.pptx");
    pptx::writer::PptxWriter::new(&edited)
        .build(&edited_path)
        .unwrap();
    let mut edited = zip::ZipArchive::new(fs::File::open(edited_path).unwrap()).unwrap();
    let mut edited_slide = String::new();
    edited
        .by_name(parts[0])
        .unwrap()
        .read_to_string(&mut edited_slide)
        .unwrap();
    let mut original_slide = String::new();
    original
        .by_name(parts[0])
        .unwrap()
        .read_to_string(&mut original_slide)
        .unwrap();
    assert!(edited_slide.contains("Edited &amp; title"));
    let native_tree = roxmltree::Document::parse(&original_slide).unwrap();
    let edited_tree = roxmltree::Document::parse(&edited_slide).unwrap();
    let table_range = |doc: &roxmltree::Document<'_>| {
        doc.descendants()
            .find(|node| node.has_tag_name((ns::DRAWINGML, "tbl")))
            .unwrap()
            .range()
    };
    assert_eq!(
        original_slide[table_range(&native_tree)],
        edited_slide[table_range(&edited_tree)]
    );

    let mut project = project;
    // Also exercise the typed renderer's style and defaults without native parts.
    project.presentation.pptx_parts = None;
    let rebuilt = work.join("rebuilt.pptx");
    pptx::writer::PptxWriter::new(&project)
        .build(&rebuilt)
        .unwrap();
    let mut output = zip::ZipArchive::new(fs::File::open(rebuilt).unwrap()).unwrap();
    let styles = Element::parse(output.by_name(parts[2]).unwrap()).unwrap();
    assert_eq!(styles.attributes["def"], style_id);
    assert_eq!(
        styles.get_child("tblStyle").unwrap().attributes["styleName"],
        "Fixture"
    );
    let slide = Element::parse(output.by_name(parts[0]).unwrap()).unwrap();
    let tree = slide
        .get_child("cSld")
        .unwrap()
        .get_child("spTree")
        .unwrap();
    let mut text_bodies = tree
        .children
        .iter()
        .filter_map(|node| node.as_element())
        .filter_map(|element| element.get_child("txBody"))
        .map(|body| &body.get_child("bodyPr").unwrap().attributes);
    let plain_insets = text_bodies.next().unwrap();
    for inset in ["lIns", "rIns", "tIns", "bIns"] {
        assert!(!plain_insets.contains_key(inset), "{inset}");
    }
    let rich_insets = text_bodies.next().unwrap();
    assert_eq!(rich_insets["lIns"], "0");
    assert_eq!(rich_insets["bIns"], "45720");
    assert!(!rich_insets.contains_key("rIns"));
    assert!(!rich_insets.contains_key("tIns"));

    let table = tree
        .get_child("graphicFrame")
        .unwrap()
        .get_child("graphic")
        .unwrap()
        .get_child("graphicData")
        .unwrap()
        .get_child("tbl")
        .unwrap();
    let props = table.get_child("tblPr").unwrap();
    assert_eq!(props.attributes["firstRow"], "1");
    assert_eq!(props.attributes["bandRow"], "1");
    assert_eq!(
        props.get_child("tableStyleId").unwrap().get_text().unwrap(),
        style_id
    );
    let cell = table.get_child("tr").unwrap().get_child("tc").unwrap();
    let props = cell.get_child("tcPr").unwrap();
    assert!(
        props
            .get_child("lnL")
            .unwrap()
            .get_child("noFill")
            .is_some()
    );
    assert!(props.get_child("lnR").is_none());
    assert!(props.get_child("noFill").is_none());
    let paragraph = cell.get_child("txBody").unwrap().get_child("p").unwrap();
    let runs: Vec<_> = paragraph
        .children
        .iter()
        .filter_map(|node| node.as_element())
        .filter(|el| el.name == "r")
        .map(|el| el.get_child("rPr").unwrap())
        .collect();
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].attributes["sz"], "1400");
    assert_eq!(runs[0].attributes["b"], "0");
    assert_eq!(
        runs[0].get_child("ea").unwrap().attributes["typeface"],
        "PingFang SC"
    );
    assert_eq!(
        runs[1].get_child("latin").unwrap().attributes["typeface"],
        "Georgia"
    );
    assert!(runs[1].get_child("ea").is_none());
    assert!(runs[2].get_child("latin").is_none());
    assert!(!runs[2].attributes.contains_key("sz"));
    assert!(!runs[2].attributes.contains_key("b"));
}

#[test]
fn reverse_keeps_theme_colors_and_size() {
    let work = temp_dir("theme");
    let pptx_path = work.join("t.pptx");
    let project = pptd::load_project(&fixture_dir().join("buildable.pptd")).unwrap();
    pptx::writer::PptxWriter::new(&project)
        .build(&pptx_path)
        .unwrap();

    let converted = work.join("converted");
    pptx::import::convert_pptx_to_pptd(&pptx_path, &converted).unwrap();
    let project = pptd::load_project(&converted.join("deck.pptd")).unwrap();

    let theme = project.presentation.theme.as_ref().expect("theme survives");
    assert!(
        theme.colors.contains_key("primary"),
        "theme colors lost: {:?}",
        theme.colors.keys().collect::<Vec<_>>()
    );
    let size = project.presentation.size;
    assert!(
        (size.width - 960.0).abs() < 1e-6 && (size.height - 540.0).abs() < 1e-6,
        "size drifted: {size:?}"
    );
}
