use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ardia_state::downloads::{Download, DownloadState, FileIdentity};

use gpui::{
    App, AppContext as _, Context, ExternalPaths, FileDragPaths, Image, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement, Styled as _, StyledImage as _, Window,
    div,
};

use crate::scale::px;

pub const FILE_DRAG_ICON: f32 = 32.0;

thread_local! {
    static VERDICTS: RefCell<HashMap<PathBuf, Option<FileIdentity>>> = RefCell::new(HashMap::new());
    static DRAG_SERIAL: Cell<u64> = const { Cell::new(0) };
}

pub struct FileDragGhost {
    icon: Option<Arc<Image>>,
}

impl Render for FileDragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size(px(FILE_DRAG_ICON))
            .children(self.icon.clone().map(|icon| {
                gpui::img(icon)
                    .size(px(FILE_DRAG_ICON))
                    .object_fit(gpui::ObjectFit::Contain)
            }))
    }
}

pub struct PrivateFileDrag(pub PathBuf);

pub fn plain_path(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .as_os_str()
            .to_string_lossy()
            .split(std::path::is_separator)
            .any(|segment| segment == "." || segment == "..")
}

fn symlinked_ancestor(path: &Path) -> bool {
    path.ancestors()
        .skip(1)
        .filter(|ancestor| !ancestor.as_os_str().is_empty())
        .any(|ancestor| {
            std::fs::symlink_metadata(ancestor).is_ok_and(|found| found.file_type().is_symlink())
        })
}

pub fn verified_file(path: &Path, recorded: Option<FileIdentity>) -> Option<FileIdentity> {
    if !plain_path(path) {
        return None;
    }
    let entry = std::fs::symlink_metadata(path).ok()?;
    if !entry.file_type().is_file() {
        return None;
    }
    let found = FileIdentity::without_following(path.to_str()?)?;
    match recorded {
        Some(recorded) => recorded.same_file(&found).then_some(found),
        None => (!symlinked_ancestor(path)).then_some(found),
    }
}

pub fn draggable_download(download: &Download) -> bool {
    download.state == DownloadState::Finished
        && !download.path.is_empty()
        && plain_path(Path::new(&download.path))
}

pub fn dragged_file(path: &str) -> Option<ExternalPaths> {
    (!path.is_empty() && plain_path(Path::new(path)))
        .then(|| ExternalPaths(smallvec::smallvec![PathBuf::from(path)]))
}

pub fn rejected(path: &Path) -> bool {
    VERDICTS.with(|verdicts| matches!(verdicts.borrow().get(path), Some(None)))
}

pub fn settle(path: &Path, found: Option<FileIdentity>) {
    VERDICTS.with(|verdicts| verdicts.borrow_mut().insert(path.to_path_buf(), found));
}

pub fn forget_verdicts() {
    VERDICTS.with(|verdicts| verdicts.borrow_mut().clear());
}

pub fn forget_verdict(path: &Path) {
    VERDICTS.with(|verdicts| verdicts.borrow_mut().remove(path));
}

pub fn outbound(path: &Path) -> Option<FileDragPaths> {
    let verified = VERDICTS.with(|verdicts| matches!(verdicts.borrow().get(path), Some(Some(_))));
    if !verified {
        return None;
    }
    ardia_telemetry::counts::count("download_files_dragged_out");
    Some(FileDragPaths::new([(path.to_path_buf(), false)]))
}

fn verify_as_the_drag_starts<T: 'static>(
    path: PathBuf,
    recorded: Option<FileIdentity>,
    window: &mut Window,
    cx: &mut App,
) {
    let serial = DRAG_SERIAL.with(|serial| {
        serial.set(serial.get() + 1);
        serial.get()
    });
    forget_verdict(&path);
    window
        .spawn(cx, async move |cx| {
            let checked = path.clone();
            let found = cx
                .background_executor()
                .spawn(async move { verified_file(&checked, recorded) })
                .await;
            let _ = cx.update(|window, cx| {
                settle(&path, found);
                if found.is_none()
                    && DRAG_SERIAL.with(Cell::get) == serial
                    && cx.active_drag_value::<T>().is_some()
                {
                    cx.stop_active_drag(window);
                }
                window.refresh();
            });
        })
        .detach();
}

fn arm<E: StatefulInteractiveElement, T: 'static>(
    element: E,
    value: T,
    path: PathBuf,
    recorded: Option<FileIdentity>,
    icon: Option<Arc<Image>>,
) -> E {
    if rejected(&path) {
        return element;
    }
    let checked = path.clone();
    element
        .on_drag(value, move |_, _, window, cx| {
            verify_as_the_drag_starts::<T>(checked.clone(), recorded, window, cx);
            let icon = icon.clone();
            cx.new(|_| FileDragGhost { icon })
        })
        .external_file_drag_payload::<T>(move |_, _, _| outbound(&path))
}

pub fn drags_file<E: StatefulInteractiveElement>(
    element: E,
    path: &str,
    recorded: Option<FileIdentity>,
    icon: Option<Arc<Image>>,
) -> E {
    let Some(file) = dragged_file(path) else {
        return element;
    };
    arm(element, file, PathBuf::from(path), recorded, icon)
}

pub fn drags_file_privately<E: StatefulInteractiveElement>(
    element: E,
    path: &str,
    recorded: Option<FileIdentity>,
    icon: Option<Arc<Image>>,
) -> E {
    if dragged_file(path).is_none() {
        return element;
    }
    let path = PathBuf::from(path);
    arm(element, PrivateFileDrag(path.clone()), path, recorded, icon)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ardia-file-drag-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(&dir).unwrap()
    }

    fn download(state: &str, path: &str) -> Download {
        serde_json::from_value(serde_json::json!({
            "id": "d1",
            "path": path,
            "state": state,
        }))
        .unwrap()
    }

    #[test]
    fn only_a_file_verified_off_the_ui_thread_leaves_the_window() {
        let dir = scratch("outbound");
        let file = dir.join("report.pdf");
        std::fs::write(&file, b"pdf").unwrap();
        assert!(
            outbound(&file).is_none(),
            "nothing leaves before it is checked"
        );
        settle(&file, verified_file(&file, None));
        assert_eq!(
            outbound(&file).map(|files| files.entries().to_vec()),
            Some(vec![(file.clone(), false)])
        );
        assert!(!rejected(&file));
        forget_verdicts();
        assert!(outbound(&file).is_none());
        let gone = dir.join("gone.pdf");
        settle(&gone, verified_file(&gone, None));
        assert!(rejected(&gone));
        assert!(outbound(&gone).is_none());
        forget_verdict(&gone);
        assert!(!rejected(&gone));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_and_dotted_paths_never_drag() {
        let dir = scratch("dotted");
        let file = dir.join("report.pdf");
        std::fs::write(&file, b"pdf").unwrap();
        assert!(dragged_file("").is_none());
        assert!(dragged_file("report.pdf").is_none());
        assert!(dragged_file("./report.pdf").is_none());
        assert!(!plain_path(Path::new("/downloads/./report.pdf")));
        assert!(!plain_path(Path::new("/downloads/../report.pdf")));
        let through_current = PathBuf::from(format!(
            "{}{}.{}report.pdf",
            dir.display(),
            std::path::MAIN_SEPARATOR,
            std::path::MAIN_SEPARATOR
        ));
        assert!(dragged_file(&through_current.to_string_lossy()).is_none());
        assert!(verified_file(&through_current, None).is_none());
        let through_parent = dir
            .join("..")
            .join(dir.file_name().unwrap())
            .join("report.pdf");
        assert!(dragged_file(&through_parent.to_string_lossy()).is_none());
        assert!(verified_file(&through_parent, None).is_none());
        assert!(dragged_file(&file.to_string_lossy()).is_some());
        assert!(verified_file(&file, None).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleted_files_and_folders_fail_the_check() {
        let dir = scratch("gone");
        let file = dir.join("report.pdf");
        std::fs::write(&file, b"pdf").unwrap();
        let recorded = verified_file(&file, None);
        assert!(recorded.is_some());
        std::fs::remove_file(&file).unwrap();
        assert!(verified_file(&file, None).is_none());
        assert!(verified_file(&file, recorded).is_none());
        assert!(verified_file(&dir, None).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_swapped_into_the_download_s_place_fails_its_recorded_identity() {
        let dir = scratch("swapped");
        let file = dir.join("report.pdf");
        std::fs::write(&file, b"pdf").unwrap();
        let recorded = verified_file(&file, None);
        assert!(verified_file(&file, recorded).is_some());
        let replacement = dir.join("replacement.pdf");
        std::fs::write(&replacement, b"other").unwrap();
        std::fs::rename(&replacement, &file).unwrap();
        assert!(
            verified_file(&file, recorded).is_none(),
            "the same path naming another file is refused"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_in_place_of_the_download_never_leaves_the_window() {
        let dir = scratch("symlink");
        let secret = dir.join("secret.txt");
        std::fs::write(&secret, b"secret").unwrap();
        let link = dir.join("report.pdf");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let secret_identity = verified_file(&secret, None);
        assert!(verified_file(&link, None).is_none());
        assert!(verified_file(&link, secret_identity).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_folder_on_the_way_needs_the_recorded_identity() {
        let dir = scratch("linked-parent");
        let real = dir.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let file = real.join("report.pdf");
        std::fs::write(&file, b"pdf").unwrap();
        let elsewhere = dir.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let other = elsewhere.join("report.pdf");
        std::fs::write(&other, b"other").unwrap();
        let linked = dir.join("linked");
        std::os::unix::fs::symlink(&elsewhere, &linked).unwrap();
        let through_link = linked.join("report.pdf");
        assert!(
            verified_file(&through_link, None).is_none(),
            "without a recorded identity a symlinked folder is refused"
        );
        let recorded = verified_file(&file, None);
        assert!(
            verified_file(&through_link, recorded).is_none(),
            "a symlinked folder leading to another file fails the identity"
        );
        assert!(
            verified_file(&through_link, verified_file(&other, None)).is_some(),
            "the recorded file itself still drags from a symlinked Downloads folder"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_finished_downloads_with_a_plain_path_drag() {
        let dir = scratch("states");
        let path = dir.join("photo.png").to_string_lossy().into_owned();
        assert!(draggable_download(&download("finished", &path)));
        for state in ["downloading", "failed", "cancelled"] {
            assert!(!draggable_download(&download(state, &path)), "{state}");
        }
        assert!(!draggable_download(&download("finished", "")));
        assert!(!draggable_download(&download("finished", "photo.png")));
        let dotted = dir
            .join("..")
            .join("photo.png")
            .to_string_lossy()
            .into_owned();
        assert!(!draggable_download(&download("finished", &dotted)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
