
use gpui_kit::{Bounds, Pixels, bounds, point, px, size};

use super::selection_geometry::{
    OutlineVertex, SelectionRowSpan, corner_rounding_radius, outline_vertices, rounded_corner,
    selection_bands, selection_paths, selection_regions,
};

fn selection_outline_polygons(
    spans: &[SelectionRowSpan],
    canvas_bounds: Bounds<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    inset: Pixels,
) -> Vec<Vec<(f32, f32)>> {
    let left = canvas_bounds.origin.x.as_f32() + inset.as_f32();
    let top = canvas_bounds.origin.y.as_f32() + inset.as_f32();
    let right =
        canvas_bounds.origin.x.as_f32() + canvas_bounds.size.width.as_f32() - inset.as_f32();
    let bottom =
        canvas_bounds.origin.y.as_f32() + canvas_bounds.size.height.as_f32() - inset.as_f32();
    if right <= left || bottom <= top {
        return Vec::new();
    }

    let cell_width = cell_width.as_f32();
    let line_height = line_height.as_f32();
    let mut polygons = Vec::new();
    for region in selection_regions(spans, left, cell_width, right) {
        let bands = selection_bands(&region, left, right, top, bottom, cell_width, line_height);
        if bands.is_empty() {
            continue;
        }
        let vertices = outline_vertices(&bands, left, right, top, bottom);
        if vertices.len() < 3 {
            continue;
        }
        let count = vertices.len();
        let mut points = Vec::new();
        for (index, vertex) in vertices.iter().enumerate() {
            let previous = &vertices[(index + count - 1) % count];
            let next = &vertices[(index + 1) % count];
            if let Some((start, control, end)) = rounded_corner(previous, vertex, next) {
                for step in 0..=8 {
                    let t = step as f32 / 8.0;
                    let u = 1.0 - t;
                    let x = u * u * start.0 + 2.0 * u * t * control.0 + t * t * end.0;
                    let y = u * u * start.1 + 2.0 * u * t * control.1 + t * t * end.1;
                    points.push((x, y));
                }
            } else {
                points.push((vertex.x, vertex.y));
            }
        }
        polygons.push(points);
    }
    polygons
}

const TOLERANCE: f32 = 0.02;

fn canvas(origin_x: f32, origin_y: f32, width: f32, height: f32) -> Bounds<Pixels> {
    bounds(
        point(px(origin_x), px(origin_y)),
        size(px(width), px(height)),
    )
}

fn row_span(viewport_row: u16, start_column: u16, end_column: u16) -> SelectionRowSpan {
    SelectionRowSpan {
        viewport_row,
        start_column,
        end_column,
    }
}

fn close(actual: f32, expected: f32) -> bool {
    (actual - expected).abs() <= TOLERANCE
}

fn assert_polygon_bounds(polygon: &[(f32, f32)], x: f32, y: f32, width: f32, height: f32) {
    let min_x = polygon.iter().map(|p| p.0).fold(f32::INFINITY, f32::min);
    let min_y = polygon.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
    let max_x = polygon
        .iter()
        .map(|p| p.0)
        .fold(f32::NEG_INFINITY, f32::max);
    let max_y = polygon
        .iter()
        .map(|p| p.1)
        .fold(f32::NEG_INFINITY, f32::max);
    let actual_w = max_x - min_x;
    let actual_h = max_y - min_y;
    assert!(
        close(min_x, x) && close(min_y, y) && close(actual_w, width) && close(actual_h, height),
        "expected ({x}, {y}, {width}, {height}), got ({min_x}, {min_y}, {actual_w}, {actual_h})",
    );
}

fn has_vertex(vertices: &[OutlineVertex], x: f32, y: f32) -> bool {
    vertices
        .iter()
        .any(|vertex| close(vertex.x, x) && close(vertex.y, y))
}

#[test]
fn single_row_selection_matches_cell_grid() {
    let spans = [row_span(2, 3, 5)];
    let content = canvas(10.0, 20.0, 100.0, 100.0);
    let paths = selection_paths(&spans, content, px(8.0), px(16.0), px(4.0));
    let polygons = selection_outline_polygons(&spans, content, px(8.0), px(16.0), px(4.0));

    assert_eq!(paths.len(), 1);
    assert_eq!(polygons.len(), 1);
    assert_polygon_bounds(&polygons[0], 38.0, 56.0, 16.0, 16.0);
}

#[test]
fn adjacent_rows_form_one_staircase_without_bridging_unselected_columns() {
    let spans = [row_span(0, 0, 4), row_span(1, 0, 6)];
    let regions = selection_regions(&spans, 0.0, 10.0, 200.0);
    assert_eq!(regions.len(), 1);

    let bands = selection_bands(&regions[0], 0.0, 200.0, 0.0, 100.0, 10.0, 20.0);
    let vertices = outline_vertices(&bands, 0.0, 200.0, 0.0, 100.0);
    assert!(has_vertex(&vertices, 40.0, 20.0));
    assert!(has_vertex(&vertices, 60.0, 20.0));
    assert!(!has_vertex(&vertices, 60.0, 0.0));

    let content = canvas(0.0, 0.0, 200.0, 100.0);
    let paths = selection_paths(&spans, content, px(10.0), px(20.0), px(0.0));
    let polygons = selection_outline_polygons(&spans, content, px(10.0), px(20.0), px(0.0));
    assert_eq!(paths.len(), 1);
    assert_eq!(polygons.len(), 1);
    assert_polygon_bounds(&polygons[0], 0.0, 0.0, 60.0, 40.0);
}

#[test]
fn adjacent_rows_without_column_overlap_stay_separate() {
    let spans = [row_span(0, 30, 80), row_span(1, 0, 10)];
    let regions = selection_regions(&spans, 0.0, 5.0, 500.0);
    assert_eq!(regions.len(), 2);

    let content = canvas(0.0, 0.0, 500.0, 100.0);
    let paths = selection_paths(&spans, content, px(5.0), px(20.0), px(0.0));
    let polygons = selection_outline_polygons(&spans, content, px(5.0), px(20.0), px(0.0));
    assert_eq!(paths.len(), 2);
    assert_eq!(polygons.len(), 2);
    assert_polygon_bounds(&polygons[0], 150.0, 0.0, 250.0, 20.0);
    assert_polygon_bounds(&polygons[1], 0.0, 20.0, 50.0, 20.0);
}

#[test]
fn viewport_clipped_corners_stay_sharp_on_content_edges() {
    let spans: Vec<SelectionRowSpan> = (0..=5).map(|row| row_span(row, 0, 20)).collect();
    let content = canvas(0.0, 0.0, 100.0, 50.0);
    let paths = selection_paths(&spans, content, px(10.0), px(10.0), px(0.0));
    let polygons = selection_outline_polygons(&spans, content, px(10.0), px(10.0), px(0.0));
    assert_eq!(paths.len(), 1);
    assert_eq!(polygons.len(), 1);
    assert_polygon_bounds(&polygons[0], 0.0, 0.0, 100.0, 50.0);

    let regions = selection_regions(&spans, 0.0, 10.0, 100.0);
    assert_eq!(regions.len(), 1);
    let bands = selection_bands(&regions[0], 0.0, 100.0, 0.0, 50.0, 10.0, 10.0);
    let vertices = outline_vertices(&bands, 0.0, 100.0, 0.0, 50.0);

    assert_eq!(vertices.len(), 4);
    assert!(vertices.iter().all(|vertex| vertex.on_boundary));
    for corner in [(0.0, 0.0), (100.0, 0.0), (100.0, 50.0), (0.0, 50.0)] {
        assert!(
            has_vertex(&vertices, corner.0, corner.1),
            "missing sharp content-edge corner {corner:?}"
        );
    }
}

#[test]
fn narrow_single_cell_clamps_corner_radius() {
    assert!(close(
        corner_rounding_radius((0.0, 0.0), (1.0, 0.0), (1.0, 1.0), 2.0),
        0.5
    ));

    let spans = [row_span(0, 0, 1)];
    let content = canvas(0.0, 0.0, 5.0, 5.0);
    let paths = selection_paths(&spans, content, px(1.0), px(1.0), px(0.0));
    let polygons = selection_outline_polygons(&spans, content, px(1.0), px(1.0), px(0.0));
    assert_eq!(paths.len(), 1);
    assert_eq!(polygons.len(), 1);
    assert_polygon_bounds(&polygons[0], 0.0, 0.0, 1.0, 1.0);

    for &(x, y) in &polygons[0] {
        assert!(x >= -TOLERANCE);
        assert!(x <= 1.0 + TOLERANCE);
        assert!(y >= -TOLERANCE);
        assert!(y <= 1.0 + TOLERANCE);
    }
}

#[test]
fn reversed_rows_sort_stably_and_duplicate_rows_keep_last_sorted_span() {
    let reversed = [row_span(1, 0, 4), row_span(0, 2, 6)];
    let regions = selection_regions(&reversed, 0.0, 10.0, 200.0);
    assert_eq!(regions.len(), 1);
    assert_eq!(regions[0][0].viewport_row, 0);
    assert_eq!(regions[0][1].viewport_row, 1);
    let content = canvas(0.0, 0.0, 200.0, 100.0);
    let paths = selection_paths(&reversed, content, px(10.0), px(20.0), px(0.0));
    let polygons = selection_outline_polygons(&reversed, content, px(10.0), px(20.0), px(0.0));
    assert_eq!(paths.len(), 1);
    assert_eq!(polygons.len(), 1);
    assert_polygon_bounds(&polygons[0], 0.0, 0.0, 60.0, 40.0);

    let duplicated = [row_span(0, 5, 7), row_span(0, 0, 2)];
    let regions = selection_regions(&duplicated, 0.0, 10.0, 200.0);
    assert_eq!(regions.len(), 1);
    assert_eq!(regions[0].len(), 1);
    assert_eq!(regions[0][0].start_column, 5);
    assert_eq!(regions[0][0].end_column, 7);
}

fn point_in_any_polygon(polygons: &[Vec<(f32, f32)>], x: f32, y: f32) -> bool {
    polygons
        .iter()
        .any(|polygon| point_in_polygon(polygon, x, y))
}

fn point_in_polygon(polygon: &[(f32, f32)], x: f32, y: f32) -> bool {
    let mut inside = false;
    let count = polygon.len();
    for index in 0..count {
        let (x1, y1) = polygon[index];
        let (x2, y2) = polygon[(index + 1) % count];
        let crosses_y = (y1 > y) != (y2 > y);
        if crosses_y {
            let intersect_x = x1 + (y - y1) * (x2 - x1) / (y2 - y1);
            if x < intersect_x {
                inside = !inside;
            }
        }
    }
    inside
}

#[test]
fn filled_path_excludes_unselected_cells_when_rows_widen_downward() {
    let spans = [row_span(0, 0, 4), row_span(1, 0, 10)];
    let content = canvas(0.0, 0.0, 200.0, 100.0);
    let paths = selection_paths(&spans, content, px(10.0), px(20.0), px(0.0));
    let polygons = selection_outline_polygons(&spans, content, px(10.0), px(20.0), px(0.0));
    assert_eq!(paths.len(), 1);
    assert_eq!(polygons.len(), 1);
    assert!(!point_in_any_polygon(&polygons, 75.0, 10.0));
    assert!(point_in_any_polygon(&polygons, 25.0, 30.0));
    assert!(point_in_any_polygon(&polygons, 75.0, 30.0));
}

#[test]
fn filled_path_excludes_unselected_cells_when_rows_narrow_downward() {
    let spans = [row_span(0, 0, 10), row_span(1, 0, 4)];
    let content = canvas(0.0, 0.0, 200.0, 100.0);
    let paths = selection_paths(&spans, content, px(10.0), px(20.0), px(0.0));
    let polygons = selection_outline_polygons(&spans, content, px(10.0), px(20.0), px(0.0));
    assert_eq!(paths.len(), 1);
    assert_eq!(polygons.len(), 1);
    assert!(point_in_any_polygon(&polygons, 75.0, 10.0));
    assert!(!point_in_any_polygon(&polygons, 75.0, 30.0));
}

#[test]
fn filled_path_keeps_only_the_narrow_overlap_connected() {
    let spans = [row_span(0, 0, 6), row_span(1, 5, 10)];
    let content = canvas(0.0, 0.0, 200.0, 100.0);
    let paths = selection_paths(&spans, content, px(10.0), px(20.0), px(0.0));
    let polygons = selection_outline_polygons(&spans, content, px(10.0), px(20.0), px(0.0));
    assert_eq!(paths.len(), 1);
    assert_eq!(polygons.len(), 1);
    assert!(point_in_any_polygon(&polygons, 55.0, 10.0));
    assert!(point_in_any_polygon(&polygons, 55.0, 30.0));
    assert!(!point_in_any_polygon(&polygons, 85.0, 10.0));
    assert!(!point_in_any_polygon(&polygons, 25.0, 30.0));
}

#[test]
fn filled_paths_leave_the_gap_between_regions_unpainted() {
    let spans = [row_span(0, 0, 2), row_span(2, 4, 6)];
    let content = canvas(0.0, 0.0, 100.0, 100.0);
    let paths = selection_paths(&spans, content, px(10.0), px(20.0), px(0.0));
    let polygons = selection_outline_polygons(&spans, content, px(10.0), px(20.0), px(0.0));
    assert_eq!(paths.len(), 2);
    assert_eq!(polygons.len(), 2);
    assert!(point_in_any_polygon(&polygons, 15.0, 10.0));
    assert!(point_in_any_polygon(&polygons, 55.0, 50.0));
    assert!(!point_in_any_polygon(&polygons, 35.0, 30.0));
    assert!(!point_in_any_polygon(&polygons, 55.0, 30.0));
    assert!(!point_in_any_polygon(&polygons, 35.0, 10.0));
    assert!(!point_in_any_polygon(&polygons, 35.0, 50.0));
}
