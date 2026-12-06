//! The blemish detector (`lcc_pipeline::blemish`, which cannot depend on the model crate) cuts features out by FaceMesh
//! landmark indices it types itself; `lcc_tflite::mediapipe` holds the same tables for the face models. Nothing but this
//! test says they are the same list, so a model or topology change that moves one cannot move the other unseen.

use lcc_pipeline::blemish::mesh;
use lcc_segment::mediapipe;

#[test]
fn the_blemish_detectors_face_mesh_tables_are_the_models() {
    assert_eq!(mesh::FACE_OVAL, mediapipe::FACE_OVAL);
    assert_eq!(mesh::EYES, mediapipe::EYES);
    assert_eq!(mesh::BROWS, mediapipe::BROWS);
    assert_eq!(mesh::LIPS_OUTER, mediapipe::LIPS_OUTER);
}

#[test]
fn every_index_the_detector_uses_exists_in_the_models_mesh() {
    let all: Vec<usize> = mesh::FACE_OVAL
        .iter()
        .chain(mesh::EYES.iter().flatten())
        .chain(mesh::BROWS.iter().flat_map(|(up, low)| up.iter().chain(low)))
        .chain(&mesh::LIPS_OUTER)
        .chain(&mesh::NOSE)
        .copied()
        .collect();
    assert!(all.iter().all(|i| *i < mesh::POINTS), "an index past the 468 face points");
    // (the detector accepts a mesh of at least its points: the models give 478, the irises last)
    const { assert!(mesh::POINTS <= mediapipe::MESH_POINTS) };
    assert!(mediapipe::IRISES.iter().all(|(c, _)| *c >= mesh::POINTS), "the irises follow the face points");
}
