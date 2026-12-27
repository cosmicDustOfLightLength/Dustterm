
use super::*;

#[test]
fn svg_text_escapes_markup_and_terminal_controls() {
    let escaped = escape_xml_text("<script a=\"&\">\0\u{1b}\u{4e2d}\u{6587}");

    assert_eq!(escaped, "&lt;script a=&quot;&amp;&quot;&gt;� \u{4e2d}\u{6587}");
}

#[test]
fn svg_text_replaces_xml_10_forbidden_noncharacters() {
    let escaped = escape_xml_text("a\u{fffe}\u{ffff}b");

    assert_eq!(escaped, "a��b");
    assert!(escaped.chars().all(is_valid_xml_10_character));
}

#[test]
fn svg_preview_truncates_at_utf8_boundary_and_marks_omission() {
    let long_text = "\u{4e2d}".repeat(MAX_RENDER_BYTES / 3 + 2);
    let (svg, _, _) = build_svg_document(&long_text).expect("SVG document is bounded");

    assert!(svg.contains("content truncated"));
    assert!(svg.len() < MAX_RENDER_BYTES * 3);
    assert!(svg.contains("\u{4e2d}"));
}

#[test]
fn dimensions_and_line_width_are_bounded_for_wide_text() {
    let line = truncate_line_columns(&"\u{754c}🙂".repeat(200), MAX_COLUMNS);
    let (width, height) = dimensions_for_lines(&[line]);

    assert!(width <= MAX_WIDTH);
    assert!(height <= MAX_HEIGHT);
    assert!(u64::from(width) * u64::from(height) <= MAX_PIXELS);
}

#[test]
fn bgra_encoder_produces_decodable_png_with_correct_channels() {
    let png = encode_bgra_png(&[0, 0, 255, 255], 1, 1).expect("one pixel encodes");

    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
        .expect("PNG can be decoded")
        .to_rgba8();
    assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0, 255]);
}

#[test]
fn bgra_encoder_rejects_invalid_buffer_and_excessive_dimensions() {
    assert_eq!(
        encode_bgra_png(&[0, 0, 0, 255], 2, 1),
        Err(ImageExportError::InvalidPixelBuffer)
    );
    assert_eq!(
        encode_bgra_png(&[], MAX_WIDTH, MAX_HEIGHT + 1),
        Err(ImageExportError::PixelBudgetExceeded)
    );
}

#[test]
fn svg_document_rejects_empty_and_oversized_input() {
    assert_eq!(
        encode_command_block_png("", &gpui_kit::SvgRenderer::new(std::sync::Arc::new(()))),
        Err(ImageExportError::Empty)
    );
    assert_eq!(
        build_svg_document(&"x".repeat(MAX_SOURCE_BYTES + 1)),
        Err(ImageExportError::SourceTooLarge)
    );
}
