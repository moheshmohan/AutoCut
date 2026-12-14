//! Settings ▸ Media ▸ Automatically refresh growing files: the check the interface makes on every
//! frame, whether there is anything to watch, stops at the project's first file media item
//! (`media_watch::has_media_files`). Listing every file and resolving its path is a scan's work,
//! a few milliseconds in a project of thousands of clips that every frame used to spend (AV351).

use std::time::{Duration, Instant};

use filmcraft_engine::media_watch::media_files;
use filmcraft_project::{ItemKind, Label, MediaRef};

use crate::support::{builder, demo_session, launch, step};

/// The shortest of `runs` timings of `f`.
fn best(runs: usize, mut f: impl FnMut()) -> Duration {
    (0..runs)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed()
        })
        .min()
        .unwrap()
}

#[test]
fn the_per_frame_check_does_not_list_the_media_files() {
    // the demo plus 20 000 file media items (made-up paths)
    let mut session = demo_session();
    let clip = session.project.items.values().find_map(|i| if let ItemKind::Media(m) = &i.kind { Some(m.clone()) } else { None }).unwrap();
    let project = std::sync::Arc::make_mut(&mut session.project);
    for i in 0..20_000 {
        let mut m = clip.clone();
        m.media = MediaRef::File { path: format!("/media/growing/take-{i:05}.mov") };
        project.add_item(&format!("take-{i:05}.mov"), Label::Iris, ItemKind::Media(m), None);
    }
    // (off while the app starts: its frames would scan the made-up files)
    session.prefs.media.refresh_growing_files = false;
    let (mut h, _tx) = launch(session, builder());
    step(&mut h);
    let app = h.state_mut();
    app.session.prefs.media.refresh_growing_files = false;
    assert!(!app.watches_growing_files(), "the setting is off");
    app.session.prefs.media.refresh_growing_files = true;
    assert!(app.watches_growing_files(), "on, with file media to watch");
    // one listing of the files, as a scan makes it (the best of a few, a fair baseline)
    let listing = best(3, || assert_eq!(media_files(&app.session.project, &app.session.media).len(), 20_000));
    // a hundred frames' checks take less than that one listing; listing on every frame, they took
    // a hundred times as long
    let checks = best(5, || {
        for _ in 0..100 {
            assert!(std::hint::black_box(&*app).watches_growing_files());
        }
    });
    assert!(checks < listing, "100 per-frame checks took {checks:?}, one listing of the files {listing:?}: the check lists them");
    app.session.prefs.media.refresh_growing_files = false;
    assert!(!app.watches_growing_files(), "off again");
}
