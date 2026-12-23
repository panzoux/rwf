//! Phase 7.24: the viewer's Image mode at the transition level.

use crate::job::{JobKind, JobSpec, OpResult, SuccessData};
use crate::media_preview::{CanonicalImage, PreviewFailure};
use crate::model::{Location, ViewerMode};
use crate::state::{update_state, Transition};
use crate::test_utils::test_state;
use std::path::PathBuf;

fn png() -> Location {
    Location::Local(PathBuf::from("/t/pic.png"))
}

fn image_jobs(r: &crate::state::StateUpdateResult) -> Vec<&JobSpec> {
    r.jobs_to_start
        .iter()
        .filter(|j| matches!(j.kind, JobKind::LoadImagePreview { .. }))
        .collect()
}

/// Run every started job through the JobManager so CompleteJob can find its kind.
fn register(state: &mut crate::AppState, r: &crate::state::StateUpdateResult) {
    for j in &r.jobs_to_start {
        state.jobs.start_job(j.clone());
    }
}

#[test]
fn reload_in_image_mode_starts_the_file_load_and_the_preview() {
    let mut state = test_state();
    let r = update_state(
        &mut state,
        Transition::ReloadViewer {
            location: png(),
            mode: ViewerMode::Image,
        },
    );
    assert_eq!(image_jobs(&r).len(), 1);
    assert!(r.jobs_to_start.iter().any(|j| matches!(
        j.kind,
        JobKind::LoadFileForViewer {
            index_lines: false,
            ..
        }
    )));
    let viewer = state.viewer.as_ref().unwrap();
    assert_eq!(viewer.mode, ViewerMode::Image);
    assert_eq!(
        viewer.image.as_ref().unwrap().job_id,
        Some(image_jobs(&r)[0].id)
    );
}

#[test]
fn test_state_has_no_cache_dir_so_preview_jobs_never_touch_the_real_cache() {
    let mut state = test_state();
    let r = update_state(
        &mut state,
        Transition::ReloadViewer {
            location: png(),
            mode: ViewerMode::Image,
        },
    );
    match &image_jobs(&r)[0].kind {
        JobKind::LoadImagePreview { cache_dir, .. } => assert_eq!(cache_dir, &None),
        _ => unreachable!(),
    }
    assert!(!r
        .jobs_to_start
        .iter()
        .any(|j| matches!(j.kind, JobKind::SweepPreviewCache { .. })));
}

#[test]
fn the_configured_hw_accel_reaches_the_preview_job() {
    let mut state = test_state();
    let hw_of = |state: &mut crate::AppState| {
        let r = update_state(
            state,
            Transition::ReloadViewer {
                location: png(),
                mode: ViewerMode::Image,
            },
        );
        match &image_jobs(&r)[0].kind {
            JobKind::LoadImagePreview { hw_accel, .. } => hw_accel.clone(),
            _ => unreachable!(),
        }
    };
    assert_eq!(hw_of(&mut state), None);
    state.config.image_preview.hw_accel = "d3d11va".to_string();
    assert_eq!(hw_of(&mut state).as_deref(), Some("d3d11va"));
}

#[test]
fn the_cache_sweep_is_started_once_per_session() {
    let mut state = test_state();
    let dir = crate::test_utils::temp_dir();
    state.storage.preview_cache = Some(dir.path().join("thumbs"));
    let sweeps = |r: &crate::state::StateUpdateResult| {
        r.jobs_to_start
            .iter()
            .filter(|j| matches!(j.kind, JobKind::SweepPreviewCache { .. }))
            .count()
    };
    let r1 = update_state(
        &mut state,
        Transition::ReloadViewer {
            location: png(),
            mode: ViewerMode::Image,
        },
    );
    let r2 = update_state(
        &mut state,
        Transition::ReloadViewer {
            location: Location::Local(PathBuf::from("/t/b.jpg")),
            mode: ViewerMode::Image,
        },
    );
    assert_eq!((sweeps(&r1), sweeps(&r2)), (1, 0));
}

#[test]
fn moving_to_another_file_cancels_the_previous_preview_and_drops_its_late_result() {
    let mut state = test_state();
    let r1 = update_state(
        &mut state,
        Transition::ReloadViewer {
            location: png(),
            mode: ViewerMode::Image,
        },
    );
    register(&mut state, &r1);
    let old = image_jobs(&r1)[0].id;
    let r2 = update_state(
        &mut state,
        Transition::ReloadViewer {
            location: Location::Local(PathBuf::from("/t/b.jpg")),
            mode: ViewerMode::Image,
        },
    );
    register(&mut state, &r2);
    assert!(
        state
            .jobs
            .active
            .get(&old)
            .is_some_and(|j| j.cancel_requested),
        "old preview job must be cancelled"
    );

    let img = CanonicalImage::new(1, 1, vec![9, 9, 9]).unwrap();
    update_state(
        &mut state,
        Transition::CompleteJob {
            job_id: old,
            result: OpResult::Success(SuccessData::ImagePreview(Ok(img))),
        },
    );
    let viewer = state.viewer.as_ref().unwrap();
    assert!(
        viewer.image.as_ref().unwrap().result.is_none(),
        "stale result must be dropped"
    );
}

#[test]
fn a_finished_preview_reaches_the_viewer() {
    let mut state = test_state();
    let r = update_state(
        &mut state,
        Transition::ReloadViewer {
            location: png(),
            mode: ViewerMode::Image,
        },
    );
    register(&mut state, &r);
    let id = image_jobs(&r)[0].id;
    let img = CanonicalImage::new(1, 1, vec![9, 9, 9]).unwrap();
    let done = update_state(
        &mut state,
        Transition::CompleteJob {
            job_id: id,
            result: OpResult::Success(SuccessData::ImagePreview(Ok(img.clone()))),
        },
    );
    assert!(done.ui_changed);
    assert_eq!(
        state
            .viewer
            .as_ref()
            .unwrap()
            .image
            .as_ref()
            .unwrap()
            .result,
        Some(Ok(img))
    );
}

#[test]
fn a_failed_preview_falls_back_to_hex_with_the_reason() {
    let mut state = test_state();
    let r = update_state(
        &mut state,
        Transition::ReloadViewer {
            location: png(),
            mode: ViewerMode::Image,
        },
    );
    register(&mut state, &r);
    let id = image_jobs(&r)[0].id;
    update_state(
        &mut state,
        Transition::CompleteJob {
            job_id: id,
            result: OpResult::Success(SuccessData::ImagePreview(Err(PreviewFailure::unavailable(
                "ffmpeg not found on PATH",
            )))),
        },
    );
    let viewer = state.viewer.as_ref().unwrap();
    assert_eq!(viewer.mode, ViewerMode::Hex);
    assert_eq!(viewer.image_failure(), Some("ffmpeg not found on PATH"));
}

#[test]
fn toggle_cycles_image_hex_text_for_media_and_text_hex_otherwise() {
    let mut state = test_state();
    update_state(
        &mut state,
        Transition::ReloadViewer {
            location: png(),
            mode: ViewerMode::Image,
        },
    );
    let mut seen = vec![];
    for _ in 0..3 {
        update_state(&mut state, Transition::ViewerToggleMode);
        seen.push(state.viewer.as_ref().unwrap().mode);
    }
    assert_eq!(
        seen,
        vec![ViewerMode::Hex, ViewerMode::Text, ViewerMode::Image]
    );

    let mut state = test_state();
    update_state(
        &mut state,
        Transition::ReloadViewer {
            location: Location::Local(PathBuf::from("/t/a.txt")),
            mode: ViewerMode::Text,
        },
    );
    update_state(&mut state, Transition::ViewerToggleMode);
    update_state(&mut state, Transition::ViewerToggleMode);
    assert_eq!(state.viewer.as_ref().unwrap().mode, ViewerMode::Text);
}

#[test]
fn closing_the_viewer_cancels_a_running_preview() {
    let mut state = test_state();
    let r = update_state(
        &mut state,
        Transition::ReloadViewer {
            location: png(),
            mode: ViewerMode::Image,
        },
    );
    register(&mut state, &r);
    let id = image_jobs(&r)[0].id;
    update_state(&mut state, Transition::CloseViewer);
    assert!(state
        .jobs
        .active
        .get(&id)
        .is_some_and(|j| j.cancel_requested));
}

#[test]
fn open_image_viewer_is_fullscreen_image_mode() {
    let mut state = test_state();
    let r = update_state(&mut state, Transition::OpenImageViewer { location: png() });
    assert_eq!(state.ui.mode, crate::model::UIMode::Viewer);
    assert_eq!(state.viewer.as_ref().unwrap().mode, ViewerMode::Image);
    assert_eq!(image_jobs(&r).len(), 1);
}
