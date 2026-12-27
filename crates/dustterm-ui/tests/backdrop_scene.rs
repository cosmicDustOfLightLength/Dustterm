
#![cfg(target_os = "windows")]

use gpui_kit::{
    BackdropFilter, Bounds, ContentMask, Hsla, PrimitiveBatch, Quad, ScaledPixels, Scene,
    Underline, point,
};

fn bounds(left: f32, top: f32, right: f32, bottom: f32) -> Bounds<ScaledPixels> {
    Bounds::from_corners(
        point(ScaledPixels(left), ScaledPixels(top)),
        point(ScaledPixels(right), ScaledPixels(bottom)),
    )
}

fn batch_position(scene: &Scene, predicate: impl Fn(&PrimitiveBatch) -> bool) -> Option<usize> {
    scene.batches().position(|batch| predicate(&batch))
}

#[test]
fn backdrop_filter_preserves_sampling_support_active_layers_and_replay() {
    let clip_bounds = bounds(0., 0., 100., 100.);
    let halo_bounds = bounds(22., 40., 27., 50.);
    let mut scene = Scene::default();
    scene.insert_primitive(Underline {
        order: 0,
        pad: 0,
        bounds: halo_bounds,
        content_mask: ContentMask {
            bounds: clip_bounds,
        },
        color: Hsla::default(),
        thickness: ScaledPixels(1.),
        wavy: Default::default(),
    });
    scene.insert_primitive(Quad {
        bounds: halo_bounds,
        content_mask: ContentMask {
            bounds: clip_bounds,
        },
        ..Quad::default()
    });
    let filter = BackdropFilter {
        bounds: bounds(30., 30., 70., 80.),
        content_mask: ContentMask {
            bounds: clip_bounds,
        },
        blur_radius: 4.,
        ..BackdropFilter::default()
    };
    scene.insert_primitive(filter);
    scene.finish();
    assert!(
        scene.backdrop_filters[0].order >= scene.quads[0].order,
        "backdrop filter must not draw before its ±3σ halo quad"
    );
    let halo_quad_batch = batch_position(
        &scene,
        |batch| matches!(batch, PrimitiveBatch::Quads(range) if range.contains(&0)),
    )
    .expect("halo quad batch should exist");
    let first_filter_batch = batch_position(
        &scene,
        |batch| matches!(batch, PrimitiveBatch::BackdropFilters(range) if range.contains(&0)),
    )
    .expect("first backdrop filter batch should exist");
    assert!(halo_quad_batch < first_filter_batch);

    scene.push_layer();
    scene.insert_primitive(filter);
    scene.insert_primitive(Quad {
        bounds: bounds(35., 35., 65., 75.),
        content_mask: ContentMask {
            bounds: clip_bounds,
        },
        ..Quad::default()
    });
    scene.pop_layer();
    scene.finish();
    assert!(scene.quads[1].order > scene.backdrop_filters[1].order);

    let mut replayed = Scene::default();
    replayed.replay(0..scene.len(), &scene);
    replayed.finish();
    assert!(replayed.backdrop_filters[0].order >= replayed.quads[0].order);
    let replayed_halo_quad_batch = batch_position(
        &replayed,
        |batch| matches!(batch, PrimitiveBatch::Quads(range) if range.contains(&0)),
    )
    .expect("replayed halo quad batch should exist");
    let replayed_first_filter_batch = batch_position(
        &replayed,
        |batch| matches!(batch, PrimitiveBatch::BackdropFilters(range) if range.contains(&0)),
    )
    .expect("replayed first backdrop filter batch should exist");
    assert!(replayed_halo_quad_batch < replayed_first_filter_batch);
    assert!(replayed.quads[1].order > replayed.backdrop_filters[1].order);
}
