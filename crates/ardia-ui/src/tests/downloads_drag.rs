use std::path::{Path, PathBuf};

use ardia_state::downloads::{Download, DownloadState};
use ardia_state::windows::Popover;
use ardia_state::{Action, DownloadId};
use gpui::{
    AppContext as _, InputEvent as _, Modifiers, MouseButton, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, TestAppContext, VisualTestContext,
};

use crate::mock::HostCall;
use crate::primitives::file_drag::PrivateFileDrag;
use crate::tests::support::Browser;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ardia-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    std::fs::canonicalize(&dir).expect("canonical dir")
}

fn download(id: &str, path: &Path, state: DownloadState, start_time: f64) -> Download {
    Download {
        id: DownloadId::new(id),
        url: format!("https://files.example/{id}"),
        filename: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path: path.to_string_lossy().into_owned(),
        state,
        paused: false,
        dangerous: None,
        received: 10.0,
        total: 10.0,
        speed: 0.0,
        mime_type: "image/png".into(),
        profile: None,
        off_the_record: None,
        staging: None,
        start_time: Some(start_time),
        file: None,
        extra: Default::default(),
    }
}

fn add(browser: &Browser, cx: &mut TestAppContext, download: Download) {
    browser.act(
        cx,
        Action::UpsertDownload {
            download: Box::new(download),
        },
    );
    crate::pages::downloads::recheck_files();
    browser.redraw(cx);
}

fn popover(browser: &Browser) -> Option<Popover> {
    browser
        .state()
        .window(browser.window.as_str())
        .and_then(|w| w.chrome.popover.clone())
}

fn button(browser: &Browser, cx: &mut TestAppContext) -> Point<Pixels> {
    browser
        .bounds(cx, "downloads-button")
        .expect("the Downloads button shows")
        .center()
}

fn press_and_move_off_button(browser: &Browser, cx: &mut TestAppContext) -> Option<PathBuf> {
    let at = button(browser, cx);
    let away = gpui::point(at.x + gpui::px(40.), at.y);
    let mut visual = VisualTestContext::from_window(browser.handle.into(), cx);
    visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.update_window(browser.handle.into(), |_, window, cx| {
        window.dispatch_event(
            MouseMoveEvent {
                position: away,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::none(),
            }
            .to_platform_input(),
            cx,
        );
        cx.active_drag_value::<PrivateFileDrag>()
            .map(|drag| drag.0.clone())
    })
    .expect("open")
}

fn release_at(browser: &Browser, cx: &mut TestAppContext, position: Point<Pixels>) {
    cx.update_window(browser.handle.into(), |_, window, cx| {
        window.dispatch_event(
            MouseMoveEvent {
                position,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::none(),
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseUpEvent {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
    })
    .expect("open");
    cx.run_until_parked();
}

fn still_dragging(browser: &Browser, cx: &mut TestAppContext) -> bool {
    cx.update_window(browser.handle.into(), |_, _, cx| cx.has_active_drag())
        .expect("open")
}

#[gpui::test]
fn the_downloads_button_drags_out_the_newest_finished_file(cx: &mut TestAppContext) {
    let dir = scratch("button-drag");
    let older = dir.join("older.png");
    let newest = dir.join("photo.png");
    std::fs::write(&older, b"png").expect("file");
    std::fs::write(&newest, b"png").expect("file");
    let browser = Browser::open(cx);
    add(
        &browser,
        cx,
        download("older", &older, DownloadState::Finished, 1_000.0),
    );
    add(
        &browser,
        cx,
        download("newest", &newest, DownloadState::Finished, 2_000.0),
    );
    let tabs_before = browser.state().tabs.len();
    assert_eq!(
        press_and_move_off_button(&browser, cx),
        Some(newest.clone()),
        "the circle drags the newest download's file"
    );
    assert!(
        crate::primitives::file_drag::outbound(&newest).is_none(),
        "nothing is offered before the file is checked off the UI thread"
    );
    cx.run_until_parked();
    assert!(
        still_dragging(&browser, cx),
        "the checked file keeps dragging"
    );
    assert_eq!(
        crate::primitives::file_drag::outbound(&newest).map(|files| files.entries().to_vec()),
        Some(vec![(newest.clone(), false)])
    );
    let at = button(&browser, cx);
    release_at(&browser, cx, at);
    assert_eq!(
        browser.state().tabs.len(),
        tabs_before,
        "dropping back on the circle opens nothing"
    );
    assert_eq!(
        popover(&browser),
        Some(Popover::Downloads),
        "a drag let go on the circle counts as its click"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn the_downloads_button_does_not_drag_an_unfinished_newest_download(cx: &mut TestAppContext) {
    let dir = scratch("button-drag-busy");
    let done = dir.join("done.png");
    let partial = dir.join("partial.zip");
    std::fs::write(&done, b"png").expect("file");
    std::fs::write(&partial, b"zip").expect("file");
    let browser = Browser::open(cx);
    add(
        &browser,
        cx,
        download("done", &done, DownloadState::Finished, 1_000.0),
    );
    add(
        &browser,
        cx,
        download("busy", &partial, DownloadState::Downloading, 2_000.0),
    );
    assert_eq!(press_and_move_off_button(&browser, cx), None);
    let at = button(&browser, cx);
    release_at(&browser, cx, at);
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_file_deleted_after_the_button_drew_stops_the_drag_and_disarms_it(cx: &mut TestAppContext) {
    let dir = scratch("button-drag-gone");
    let file = dir.join("gone.png");
    std::fs::write(&file, b"png").expect("file");
    let browser = Browser::open(cx);
    add(
        &browser,
        cx,
        download("gone", &file, DownloadState::Finished, 1_000.0),
    );
    std::fs::remove_file(&file).expect("delete");
    assert_eq!(
        press_and_move_off_button(&browser, cx),
        Some(file.clone()),
        "the drag starts before the file is checked"
    );
    cx.run_until_parked();
    assert!(
        !still_dragging(&browser, cx),
        "the check stops the drag once the file is gone"
    );
    assert!(crate::primitives::file_drag::outbound(&file).is_none());
    let at = button(&browser, cx);
    release_at(&browser, cx, at);
    browser.redraw(cx);
    assert_eq!(
        press_and_move_off_button(&browser, cx),
        None,
        "the circle no longer drags a file it found gone"
    );
    release_at(&browser, cx, at);
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_file_dropped_on_the_downloads_button_from_another_app_still_reaches_the_window(
    cx: &mut TestAppContext,
) {
    let dir = scratch("button-drop-through");
    let extension = dir.join("extension.crx");
    std::fs::write(&extension, b"crx").expect("file");
    let browser = Browser::open(cx);
    add(
        &browser,
        cx,
        download("ext", &extension, DownloadState::Finished, 1_000.0),
    );
    let at = button(&browser, cx);
    let mut visual = VisualTestContext::from_window(browser.handle.into(), cx);
    visual.simulate_event(gpui::FileDropEvent::Entered {
        position: at,
        paths: gpui::ExternalPaths(smallvec::smallvec![extension.clone()]),
    });
    visual.simulate_event(gpui::FileDropEvent::Pending { position: at });
    visual.simulate_event(gpui::FileDropEvent::Submit { position: at });
    visual.run_until_parked();
    let installed: Vec<String> = browser
        .host
        .calls()
        .iter()
        .filter_map(|call| match call {
            HostCall::InstallCrx { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        installed,
        vec![extension.to_string_lossy().into_owned()],
        "the window's own drop handler still gets the file"
    );
    assert_eq!(
        popover(&browser),
        None,
        "an outside drop never toggles the panel"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
