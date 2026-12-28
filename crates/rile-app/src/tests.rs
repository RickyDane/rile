//! Headless UI integration tests: real workspace, real (temporary) files,
//! simulated keyboard input.

use std::fs;
use std::path::Path;
use std::time::Duration;

use gpui_kit::{AnyWindowHandle, AppContext, Entity, TestAppContext};
use rile_core::history::Location;

use crate::actions;
use crate::workspace::Workspace;

const TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn setup(dir: &Path, cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Workspace>) {
    // No network update checks or plugin compilation in tests.
    setup_with(dir, "update_check_on_start = false\nplugins_enabled = false\nfavorites = []\n", None, cx)
}

/// RILE_CONFIG_DIR is process-global: `setup` holds this until the workspace has
/// read it; tests that save and reload settings hold it across both.
pub(crate) fn config_lock() -> std::sync::MutexGuard<'static, ()> {
    static SETUP: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SETUP.lock().unwrap_or_else(|e| e.into_inner())
}

fn setup_with(
    dir: &Path,
    settings: &str,
    plugin: Option<&Path>,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<Workspace>) {
    let _guard = config_lock();
    let config = tempfile::tempdir().unwrap().keep();
    fs::write(config.join("settings.toml"), settings).unwrap();
    if let Some(plugin) = plugin {
        fs::create_dir_all(config.join("plugins")).unwrap();
        fs::copy(plugin, config.join("plugins/hello.wasm")).unwrap();
    }
    // SAFETY: tests in this module don't read the environment concurrently.
    unsafe { std::env::set_var("RILE_CONFIG_DIR", config) };
    crate::pane::WATCH_FS.store(false, std::sync::atomic::Ordering::Relaxed);
    let dir = dir.to_path_buf();
    cx.update(|cx| {
        gpui_kit::init(cx);
        actions::bind_keys(cx);
        crate::open_workspace(Location::Dir(dir), None, cx).unwrap()
    })
}

async fn wait_for_names(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    ws: &Entity<Workspace>,
    expected: &[&str],
) {
    let _ = window;
    let expected: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    let start = std::time::Instant::now();
    loop {
        // File work runs on real threads, so poll with wall-clock time.
        cx.run_until_parked();
        let names: Vec<String> = cx.update(|cx| {
            ws.read(cx).pane().read(cx).entries().iter().map(|e| e.name.to_string()).collect()
        });
        if names == expected {
            return;
        }
        assert!(start.elapsed() < TIMEOUT, "expected {expected:?}, got {names:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Polls (running the executor) until `check` passes.
fn wait_until(cx: &mut TestAppContext, what: &str, mut check: impl FnMut(&mut gpui_kit::App) -> bool) {
    let start = std::time::Instant::now();
    loop {
        cx.run_until_parked();
        if cx.update(|cx| check(cx)) {
            return;
        }
        assert!(start.elapsed() < TIMEOUT, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Presses `keys`, written with macOS bindings; off macOS they become the
/// equivalents `actions::bind_keys` registers there.
fn press(cx: &mut TestAppContext, window: AnyWindowHandle, keys: &[&str]) {
    for k in keys {
        cx.simulate_keystrokes(window, &platform_keys(k));
        cx.run_until_parked();
    }
}

fn platform_keys(keys: &str) -> String {
    if cfg!(target_os = "macos") {
        return keys.to_string();
    }
    match keys {
        "cmd-alt-n" => "ctrl-shift-e".into(),
        "cmd-ctrl-t" => "ctrl-shift-b".into(),
        "cmd-alt-o" => "ctrl-shift-right".into(),
        "cmd-y" => "f3".into(),
        "cmd-down" => "ctrl-end".into(),
        "cmd-alt-a" => "ctrl-shift-a".into(),
        "cmd-alt-z" => "ctrl-h".into(),
        _ => keys.replace("cmd-", "ctrl-"),
    }
}

#[cfg(any(target_os = "macos", windows))]
#[gpui_kit::test]
fn login_launch_only_hides_when_a_tray_is_available(cx: &mut TestAppContext) {
    let login = vec![rile_services::autostart::BACKGROUND_FLAG.into()];
    cx.update(|cx| {
        assert!(!crate::background::start_hidden(&login, cx), "failed tray installation must leave a visible window");
        cx.set_global(crate::background::RunningInTray);
        assert!(crate::background::start_hidden(&login, cx));
        assert!(!crate::background::start_hidden(&[], cx), "normal launches should be visible");
        assert!(!crate::background::start_hidden(&["--backups".into()], cx));
    });
}

#[cfg(any(target_os = "macos", windows))]
#[gpui_kit::test]
async fn tray_close_preserves_workspace_and_reopens_same_window(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (window, ws) = setup(dir.path(), cx);
    wait_for_names(cx, window, &ws, &[]).await;
    let _guard = config_lock();
    // Model successful tray installation without creating a native status item
    // in GPUI's simulated application.
    cx.update(|cx| cx.set_global(crate::background::RunningInTray));
    let weak = ws.downgrade();
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    assert!(!visual.simulate_close(), "tray mode must veto destruction of the workspace window");
    drop(ws);
    cx.run_until_parked();
    assert!(weak.upgrade().is_some(), "the window keeps the workspace and Nearby tasks alive");
    cx.update(crate::reopen);
    cx.update(crate::reopen);
    assert_eq!(cx.windows(), vec![window], "reopening must not start a second workspace/server");
    cx.update(|cx| {
        let ws = weak.upgrade().unwrap();
        assert_eq!(ws.read(cx).current_dir(cx).as_deref(), Some(dir.path()));
    });
    // Explicit Quit must still perform the normal persistence/shutdown path.
    cx.update(crate::quit);
    assert_eq!(rile_core::settings::Settings::load().last_location.as_deref(), Some(dir.path()));
}

#[gpui_kit::test]
async fn dock_reopen_after_window_close(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (window, ws) = setup_with(
        dir.path(),
        "update_check_on_start = false\nplugins_enabled = false\nfavorites = []\nstart_location = \"lastvisited\"\n",
        None,
        cx,
    );
    let _guard = config_lock();
    wait_for_names(cx, window, &ws, &[]).await;

    // Reopening a live window must not create a duplicate.
    cx.update(crate::reopen);
    assert_eq!(cx.windows(), vec![window]);
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    assert!(visual.simulate_close());
    assert_eq!(rile_core::settings::Settings::load().last_location.as_deref(), Some(dir.path()));
    // simulate_close invokes the native close callback; emulate the platform's
    // subsequent removal of the window as well.
    cx.update_window(window, |_, window, _| window.remove_window()).unwrap();
    drop(ws);
    cx.run_until_parked();
    assert!(cx.windows().is_empty());

    cx.update(crate::reopen);
    let reopened = cx.windows();
    assert_eq!(reopened.len(), 1);
    assert_ne!(reopened[0], window);
    let ws = cx.update(|cx| cx.global::<crate::views::WorkspaceHandle>().0.upgrade().unwrap());
    assert_eq!(cx.update(|cx| ws.read(cx).current_dir(cx)), Some(dir.path().to_path_buf()));
    cx.update(crate::reopen);
    assert_eq!(cx.windows(), reopened);
}

#[gpui_kit::test]
async fn external_open_queues_reveal_before_launch(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    let requests = crate::external_open::Requests::default();
    requests.dispatch(vec![root.join("sub")], true);
    let (window, ws) = setup(&root, cx);
    let _guard = config_lock();
    cx.update(|cx| requests.ready(cx));
    wait_until(cx, "queued cold-launch reveal", |cx| {
        ws.read(cx).pane().read(cx).selected_paths() == vec![root.join("sub")]
    });
    assert_eq!(cx.update(|cx| ws.read(cx).current_dir(cx)), Some(root));
    assert_eq!(cx.windows(), vec![window]);
}

#[gpui_kit::test]
async fn external_open_reuses_window_and_reveals_in_current_folder(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    let a = root.join("a.txt");
    let b = root.join("b.txt");
    fs::write(&a, "a").unwrap();
    fs::write(&b, "b").unwrap();
    let (window, ws) = setup(&root, cx);
    let _guard = config_lock();
    wait_for_names(cx, window, &ws, &["sub", "a.txt", "b.txt"]).await;

    // Already-loaded directory: a reload is necessary to apply pending_select.
    cx.update(|cx| crate::external_open::open(vec![a.clone(), b.clone()], true, cx));
    wait_until(cx, "external multi-file reveal", |cx| {
        let selected = ws.read(cx).pane().read(cx).selected_paths();
        selected.len() == 2 && selected.contains(&a) && selected.contains(&b)
    });
    assert_eq!(cx.windows(), vec![window]);

    cx.update(|cx| crate::external_open::open(vec![root.join("sub")], false, cx));
    wait_for_names(cx, window, &ws, &[]).await;
    assert_eq!(cx.update(|cx| ws.read(cx).current_dir(cx)), Some(root.join("sub")));
    assert_eq!(cx.windows(), vec![window]);

    // A revealed folder is selected in its parent, rather than entered.
    cx.update(|cx| crate::external_open::open(vec![root.join("sub")], true, cx));
    wait_until(cx, "external folder reveal", |cx| {
        ws.read(cx).pane().read(cx).selected_paths() == vec![root.join("sub")]
    });
    assert_eq!(cx.update(|cx| ws.read(cx).current_dir(cx)), Some(root));
}

#[gpui_kit::test]
async fn external_open_recovers_after_close_and_opens_multiple_folders(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("one")).unwrap();
    fs::create_dir(root.join("two")).unwrap();
    let (window, ws) = setup(&root, cx);
    let _guard = config_lock();
    cx.update_window(window, |_, window, _| window.remove_window()).unwrap();
    drop(ws);
    cx.run_until_parked();
    assert!(cx.windows().is_empty());

    cx.update(|cx| crate::external_open::open(vec![root.join("one"), root.join("two")], false, cx));
    assert_eq!(cx.windows().len(), 2);
    let ws = cx.update(|cx| cx.global::<crate::MainWindow>().1.upgrade().unwrap());
    assert_eq!(cx.update(|cx| ws.read(cx).current_dir(cx)), Some(root.join("two")));
}

#[gpui_kit::test]
async fn copy_paste_rename_and_navigate(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("a.txt"), "hello").unwrap();

    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["sub", "a.txt"]).await;

    // Select a.txt, copy, paste -> "a copy.txt" appears and gets selected.
    press(cx, window, &["down", "down", "cmd-c", "cmd-v"]);
    wait_for_names(cx, window, &ws, &["sub", "a copy.txt", "a.txt"]).await;
    assert_eq!(fs::read_to_string(root.join("a copy.txt")).unwrap(), "hello");
    let selected = cx.update(|cx| ws.read(cx).pane().read(cx).selected_paths());
    assert_eq!(selected, [root.join("a copy.txt")]);

    // Cut it and paste into "sub".
    press(cx, window, &["cmd-x", "home", "enter"]);
    wait_for_names(cx, window, &ws, &[]).await;
    press(cx, window, &["cmd-v"]);
    wait_for_names(cx, window, &ws, &["a copy.txt"]).await;
    assert!(!root.join("a copy.txt").exists());

    // Back to the parent, which preselects "sub".
    press(cx, window, &["cmd-["]);
    wait_for_names(cx, window, &ws, &["sub", "a.txt"]).await;
    let cursor = cx.update(|cx| ws.read(cx).pane().read(cx).cursor_entry().map(|e| e.name.to_string()));
    assert_eq!(cursor.as_deref(), Some("sub"));

    // New folder opens the rename dialog; typing a name + enter renames it.
    press(cx, window, &["cmd-shift-n"]);
    wait_for_names(cx, window, &ws, &["sub", "untitled folder", "a.txt"]).await;
    cx.simulate_input(window, "docs");
    press(cx, window, &["enter"]);
    wait_for_names(cx, window, &ws, &["docs", "sub", "a.txt"]).await;

    // Duplicate, then permanent delete with confirmation.
    cx.update(|cx| ws.update(cx, |ws, cx| {
        let pane = ws.pane().clone();
        pane.update(cx, |p, cx| p.cursor_to(2, false, cx));
    }));
    press(cx, window, &["cmd-d"]);
    wait_for_names(cx, window, &ws, &["docs", "sub", "a copy.txt", "a.txt"]).await;
    press(cx, window, &["cmd-shift-backspace", "enter"]);
    wait_for_names(cx, window, &ws, &["docs", "sub", "a.txt"]).await;
}

#[gpui_kit::test]
async fn paste_clipboard_images(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &[]).await;

    // Both PNG and JPEG clipboard data must produce real .jpeg files.
    for (format, name) in [
        (gpui_kit::ImageFormat::Png, "pasted image.jpeg"),
        (gpui_kit::ImageFormat::Jpeg, "pasted image copy.jpeg"),
    ] {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut bytes, image::ImageFormat::from_extension(format.extension()).unwrap())
            .unwrap();
        let bytes = bytes.into_inner();
        cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_image(
            &gpui_kit::Image::from_bytes(format, bytes.clone()),
        )));
        press(cx, window, &["cmd-v"]);
        wait_until(cx, "pasted image selection", |cx| {
            ws.read(cx).pane().read(cx).selected_paths() == [root.join(name)]
        });
        let saved = fs::read(root.join(name)).unwrap();
        assert_eq!(image::guess_format(&saved).unwrap(), image::ImageFormat::Jpeg);
        let decoded = image::load_from_memory(&saved).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2, 2));
    }

    // Pasting again must not overwrite the existing image.
    let original = fs::read(root.join("pasted image.jpeg")).unwrap();
    press(cx, window, &["cmd-v"]);
    wait_for_names(cx, window, &ws, &["pasted image copy 2.jpeg", "pasted image copy.jpeg", "pasted image.jpeg"]).await;
    assert_eq!(fs::read(root.join("pasted image.jpeg")).unwrap(), original);
}

#[gpui_kit::test]
async fn paste_image_overrides_cut_files_in_current_directory(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("a.txt"), "keep me").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["sub", "a.txt"]).await;
    press(cx, window, &["down", "down", "cmd-x", "home", "enter"]);
    wait_for_names(cx, window, &ws, &[]).await;

    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(2, 2).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_image(
        &gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Png, bytes.into_inner()),
    )));
    press(cx, window, &["cmd-v"]);
    wait_for_names(cx, window, &ws, &["pasted image.jpeg"]).await;
    let saved = image::open(root.join("sub/pasted image.jpeg")).unwrap().to_rgb8();
    assert_eq!(saved.get_pixel(0, 0).0, [255, 255, 255]);
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "keep me");
    cx.update(|cx| {
        assert!(ws.read(cx).clipboard.items.is_none());
        assert!(ws.read(cx).pane().read(cx).cut_paths.is_empty());
    });
}

#[gpui_kit::test]
async fn pdf_page_layout_and_control_scroll_zoom(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, ScrollDelta, ScrollEvent, VisualTestContext, point, px};
    use std::sync::Arc;
    use crate::workspace::preview::Loaded;

    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let path = root.join("two-pages.pdf");
    fs::write(&path, "preview fixture").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["two-pages.pdf"]).await;
    press(cx, window, &["down", "space"]);
    wait_until(cx, "preview loaded", |cx| ws.read(cx).preview.loaded.is_some());

    // Inject two rasterized portrait pages, avoiding platform PDF dependencies.
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(600, 900).write_to(&mut png, image::ImageFormat::Png).unwrap();
    let page = Arc::new(gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Png, png.into_inner()));
    cx.update(|cx| ws.update(cx, |ws, cx| {
        ws.preview.loaded = Some((path, Arc::new(Loaded::Pdf { pages: 2 }), Arc::new(Vec::new())));
        ws.preview.pdf_pages = vec![page.clone(), page];
        cx.notify();
    }));

    let mut vcx = VisualTestContext::from_window(window, cx);
    vcx.run_until_parked();
    let first = vcx.debug_bounds("pdf-page-0").unwrap();
    let second = vcx.debug_bounds("pdf-page-1").unwrap();
    assert!((f32::from(first.size.height) / f32::from(first.size.width) - 1.5).abs() < 0.01);
    assert!(second.top() >= first.bottom());
    assert!(f32::from(second.top() - first.bottom()) < 60., "pages should have only a small gap");

    let position = vcx.debug_bounds("pdf-pages").unwrap().center();
    let scroll = |y, control| ScrollEvent {
        position,
        delta: ScrollDelta::Lines(point(0., y)),
        modifiers: Modifiers { control, ..Modifiers::none() },
        ..Default::default()
    };
    vcx.simulate_event(scroll(1., true));
    vcx.run_until_parked();
    let enlarged = vcx.debug_bounds("pdf-page-0").unwrap();
    assert!(enlarged.size.width > first.size.width, "Ctrl+scroll up should zoom in");
    assert!(enlarged.size.width < first.size.width * 1.1, "wheel zoom should not snap to 25% steps");
    assert!((enlarged.origin.y - first.origin.y).abs() < px(1.), "zoom should not also scroll");
    vcx.simulate_event(scroll(-1., true));
    vcx.run_until_parked();
    let restored = vcx.debug_bounds("pdf-page-0").unwrap();
    assert!((restored.size.width - first.size.width).abs() < px(1.));
    vcx.simulate_event(scroll(-3., false));
    vcx.run_until_parked();
    let scrolled = vcx.debug_bounds("pdf-page-0").unwrap();
    assert_eq!(scrolled.size.width, restored.size.width);
    assert!(scrolled.origin.y < restored.origin.y, "ordinary scrolling should still move the pages");

    // Test away from the top edge, where clamping can hide accidental scrolling.
    vcx.simulate_event(scroll(-1., true));
    vcx.run_until_parked();
    let zoomed_out = vcx.debug_bounds("pdf-page-0").unwrap();
    assert!((zoomed_out.origin.y - scrolled.origin.y).abs() < px(1.), "Ctrl+scroll down must not scroll");
    vcx.simulate_event(scroll(1., true));
    vcx.run_until_parked();
    let zoomed_back = vcx.debug_bounds("pdf-page-0").unwrap();
    assert!((zoomed_back.origin.y - scrolled.origin.y).abs() < px(1.), "Ctrl+scroll up must not scroll");

    vcx.simulate_event(scroll(-2., true));
    vcx.run_until_parked();
    let half = vcx.debug_bounds("pdf-page-0").unwrap();
    let second = vcx.debug_bounds("pdf-page-1").unwrap();
    assert!(half.size.width < first.size.width);
    assert!((f32::from(half.size.height) / f32::from(half.size.width) - 1.5).abs() < 0.01);
    assert!(f32::from(second.top() - half.bottom()) < 60., "zooming out should not leave intrinsic-height gaps");

    // Enlarge beyond the viewport, then pan horizontally and vertically.
    vcx.simulate_event(scroll(20., true));
    vcx.run_until_parked();
    let before_drag = vcx.debug_bounds("pdf-page-0").unwrap();
    let dragged_to = position - point(px(30.), px(40.));
    vcx.simulate_mouse_down(position, gpui_kit::MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(dragged_to, gpui_kit::MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    let after_drag = vcx.debug_bounds("pdf-page-0").unwrap();
    assert!((after_drag.left() - before_drag.left() + px(30.)).abs() < px(1.), "drag pans horizontally");
    assert!((after_drag.top() - before_drag.top() + px(40.)).abs() < px(1.), "drag pans vertically");

    // Releasing outside the popup must stop panning.
    vcx.simulate_mouse_up(point(px(1.), px(1.)), gpui_kit::MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(position, gpui_kit::MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(vcx.debug_bounds("pdf-page-0").unwrap().origin, after_drag.origin);
}

fn clipboard(cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
}

fn set_clipboard(cx: &mut TestAppContext, text: &str) {
    cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.into())));
}

#[gpui_kit::test]
async fn copy_folder_path_ignores_selection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.txt"), "a").unwrap();
    let (window, ws) = setup(dir.path(), cx);
    wait_for_names(cx, window, &ws, &["a.txt"]).await;
    let folder = cx.update(|cx| ws.read(cx).pane().read(cx).dir_path()).unwrap();
    let folder = folder.display().to_string();

    press(cx, window, &["cmd-shift-c"]);
    assert_eq!(clipboard(cx), Some(folder.clone()), "nothing selected");

    press(cx, window, &["down"]);
    set_clipboard(cx, "before");
    press(cx, window, &["cmd-shift-c"]);
    assert_eq!(clipboard(cx), Some(folder.clone()), "a file selected");
    press(cx, window, &["cmd-alt-c"]);
    assert_eq!(clipboard(cx), Some(Path::new(&folder).join("a.txt").display().to_string()));

    // A click on the sidebar's empty space leaves the shortcut working.
    cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx)).unwrap();
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    visual.simulate_click(gpui_kit::point(gpui_kit::px(8.), gpui_kit::px(600.)), Default::default());
    set_clipboard(cx, "before");
    press(cx, window, &["cmd-shift-c"]);
    assert_eq!(clipboard(cx), Some(folder.clone()), "after clicking the sidebar");

    // In a text field the shortcut leaves the clipboard alone, and copying the
    // field's text still works.
    press(cx, window, &["cmd-l", "cmd-a"]);
    set_clipboard(cx, "before");
    press(cx, window, &["cmd-shift-c"]);
    assert_eq!(clipboard(cx).as_deref(), Some("before"), "in the path field");
    press(cx, window, &["cmd-c"]);
    assert_eq!(clipboard(cx), Some(folder.clone()), "the field's own copy");
    press(cx, window, &["escape"]);

    // Home has no folder.
    press(cx, window, &["cmd-shift-h"]);
    set_clipboard(cx, "before");
    press(cx, window, &["cmd-shift-c"]);
    assert_eq!(clipboard(cx).as_deref(), Some("before"), "on Home");
}

#[gpui_kit::test]
async fn copy_folder_path_follows_the_active_pane(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    let (window, ws) = setup(dir.path(), cx);
    wait_for_names(cx, window, &ws, &["sub"]).await;
    let root = cx.update(|cx| ws.read(cx).pane().read(cx).dir_path()).unwrap();

    // The second pane opens on the same folder; take it into "sub".
    press(cx, window, &["cmd-shift-d", "tab"]);
    wait_for_names(cx, window, &ws, &["sub"]).await;
    press(cx, window, &["down", "enter"]);
    wait_for_names(cx, window, &ws, &[]).await;
    press(cx, window, &["cmd-shift-c"]);
    assert_eq!(clipboard(cx), Some(root.join("sub").display().to_string()));
    press(cx, window, &["tab", "cmd-shift-c"]);
    assert_eq!(clipboard(cx), Some(root.display().to_string()));
}

#[gpui_kit::test]
async fn sorting_and_hidden_files(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("big.bin"), vec![0u8; 1000]).unwrap();
    fs::write(root.join("small.bin"), "x").unwrap();
    fs::write(root.join(".secret"), "").unwrap();

    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["big.bin", "small.bin"]).await;

    cx.update(|cx| {
        let pane = ws.read(cx).pane().clone();
        pane.update(cx, |p, cx| {
            p.set_sort(rile_core::SortKey::Size, cx);
            p.set_sort(rile_core::SortKey::Size, cx); // toggles to descending
        });
    });
    wait_for_names(cx, window, &ws, &["big.bin", "small.bin"]).await;
    cx.update(|cx| ws.read(cx).pane().clone().update(cx, |p, cx| p.set_sort(rile_core::SortKey::Size, cx)));
    wait_for_names(cx, window, &ws, &["small.bin", "big.bin"]).await;

    press(cx, window, &["cmd-shift-."]);
    wait_for_names(cx, window, &ws, &[".secret", "small.bin", "big.bin"]).await;
}

#[gpui_kit::test]
async fn views_quicklook_properties_and_typeahead(cx: &mut TestAppContext) {
    use rile_core::settings::ViewKind;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    for name in ["apple.txt", "banana.txt", "cherry.txt", "date.txt"] {
        fs::write(root.join(name), format!("{name}\nsecond line")).unwrap();
    }
    fs::create_dir(root.join("folder")).unwrap();
    fs::write(root.join("folder/inner.txt"), "x").unwrap();

    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["folder", "apple.txt", "banana.txt", "cherry.txt", "date.txt"]).await;
    let pane = cx.update(|cx| ws.read(cx).pane().clone());
    let cursor_name = |cx: &mut TestAppContext| cx.update(|cx| pane.read(cx).cursor_entry().map(|e| e.name.to_string()));

    // Type-ahead jumps to the first match.
    cx.simulate_input(window, "ch");
    cx.run_until_parked();
    assert_eq!(cursor_name(cx).as_deref(), Some("cherry.txt"));

    // Grid view: left/right move by one item.
    press(cx, window, &["cmd-2"]);
    assert_eq!(cx.update(|cx| pane.read(cx).view), ViewKind::Grid);
    press(cx, window, &["left"]);
    assert_eq!(cursor_name(cx).as_deref(), Some("banana.txt"));

    // Columns view: left goes to the parent folder.
    press(cx, window, &["cmd-3"]);
    assert_eq!(cx.update(|cx| pane.read(cx).view), ViewKind::Columns);
    press(cx, window, &["cmd-1"]);

    // Quick Look opens with space, loads a text preview, follows the cursor, closes with escape.
    press(cx, window, &["space"]);
    wait_until(cx, "quick look text", |cx| {
        let ws = ws.read(cx);
        ws.preview.quicklook
            && ws.preview.loaded.as_ref().is_some_and(|(p, _, lines)| p.ends_with("banana.txt") && lines.len() == 2)
    });
    press(cx, window, &["down"]);
    wait_until(cx, "preview follows cursor", |cx| {
        ws.read(cx).preview.loaded.as_ref().is_some_and(|(p, ..)| p.ends_with("cherry.txt"))
    });
    press(cx, window, &["escape"]);
    assert!(!cx.update(|cx| ws.read(cx).preview.quicklook));
    // Escape closed the preview but kept the selection.
    assert_eq!(cursor_name(cx).as_deref(), Some("cherry.txt"));

    // Properties dialog for a folder computes recursive totals.
    cx.update(|cx| pane.update(cx, |p, cx| p.cursor_to(0, false, cx)));
    // Properties open in the Quick Look card, not a dialog.
    press(cx, window, &["cmd-i"]);
    wait_until(cx, "properties preview", |cx| {
        let p = &ws.read(cx).preview;
        p.quicklook && p.properties_only && p.properties_view.is_some()
    });
}

#[gpui_kit::test]
async fn quicklook_code_edit_and_save(cx: &mut TestAppContext) {
    for (name, language, text) in [
        ("main.rs", "rs", "fn main() {}\n"),
        ("App.cs", "cs", "class App {}\n"),
        ("App.sln", "sln", "\u{feff}Microsoft Visual Studio Solution File, Format Version 12.00\r\nGlobal\r\nEndGlobal\r\n"),
        ("App.csproj", "xml", "<Project Sdk=\"Microsoft.NET.Sdk\" />\n"),
        ("App.slnx", "xml", "<Solution />\n"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        let path = root.join(name);
        fs::write(&path, text).unwrap();
        assert!(crate::workspace::text_edit::is_editable(&path));
        let (window, ws) = setup(&root, cx);
        wait_for_names(cx, window, &ws, &[name]).await;
        let pane = cx.update(|cx| ws.read(cx).pane().clone());
        cx.update(|cx| pane.update(cx, |p, cx| p.cursor_to(0, false, cx)));
        press(cx, window, &["space"]);
        wait_until(cx, "code preview", |cx| ws.read(cx).preview.loaded.as_ref().is_some_and(|(p, ..)| p == &path));
        window.update(cx, |_, w, cx| ws.update(cx, |ws, cx| ws.start_editing(w, cx))).unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let ed = ws.read(cx).preview.editor.as_ref().unwrap();
            let state = ed.state.as_editor().expect("code files use Kit Editor");
            assert_eq!(state.read(cx).language_name().as_ref(), language, "{name}");
            assert!(!ed.dirty(cx), "opening {name} must preserve its contents");
        });
        press(cx, window, &["cmd-down"]);
        cx.simulate_input(window, "edited");
        press(cx, window, &["cmd-s"]);
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{text}edited"), "{name}");
        cx.simulate_input(window, "!");
        window.update(cx, |_, _, cx| ws.update(cx, |ws, cx| ws.finish_editing(false, cx))).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{text}edited"));
    }
}

#[gpui_kit::test]
async fn quicklook_markdown_edit_and_save(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("notes.md"), "# Title\n\n- item\n").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["notes.md"]).await;
    let pane = cx.update(|cx| ws.read(cx).pane().clone());
    cx.update(|cx| pane.update(cx, |p, cx| p.cursor_to(0, false, cx)));
    press(cx, window, &["space"]);
    wait_until(cx, "markdown preview", |cx| ws.read(cx).preview.loaded.as_ref().is_some_and(|(p, ..)| p.ends_with("notes.md")));

    window.update(cx, |_, w, cx| ws.update(cx, |ws, cx| ws.start_editing(w, cx))).unwrap();
    cx.run_until_parked();
    assert!(cx.update(|cx| ws.read(cx).preview.editor.is_some()));
    // Typing goes into the editor (not type-ahead), ⌘S writes the file.
    press(cx, window, &["cmd-down"]);
    cx.simulate_input(window, "more");
    press(cx, window, &["cmd-s"]);
    assert_eq!(fs::read_to_string(root.join("notes.md")).unwrap(), "# Title\n\n- item\nmore");
    assert!(cx.update(|cx| ws.read(cx).preview.quicklook));

    // Edits left unsaved are kept when Quick Look closes.
    cx.simulate_input(window, "!");
    window.update(cx, |_, _, cx| ws.update(cx, |ws, cx| ws.finish_editing(true, cx))).unwrap();
    cx.run_until_parked();
    assert!(cx.update(|cx| ws.read(cx).preview.editor.is_none()));
    assert!(fs::read_to_string(root.join("notes.md")).unwrap().ends_with("more!"));
}

#[gpui_kit::test]
async fn properties_footer_stays_visible_while_scrolling(cx: &mut TestAppContext) {
    use gpui_kit::{ScrollDelta, ScrollEvent, VisualTestContext, point, px};

    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("file.txt"), "properties fixture").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["file.txt"]).await;
    press(cx, window, &["down", "cmd-i"]);
    wait_until(cx, "properties preview", |cx| ws.read(cx).preview.quicklook);

    let mut vcx = VisualTestContext::from_window(window, cx);
    vcx.run_until_parked();
    let card = vcx.debug_bounds("quicklook-card").unwrap();
    let body = vcx.debug_bounds("properties-body").unwrap();
    let footer = vcx.debug_bounds("properties-footer").unwrap();
    assert!(footer.bottom() <= card.bottom(), "Copy Path must be visible before scrolling");
    assert!((footer.left() - card.left()).abs() <= px(1.), "footer must reach the left edge");
    assert!((footer.right() - card.right()).abs() <= px(1.), "footer must reach the right edge");
    assert!((footer.bottom() - card.bottom()).abs() <= px(1.), "footer must reach the bottom edge");
    assert!(body.bottom() <= footer.top(), "properties must not overlap the footer");
    assert!(vcx.debug_bounds("properties-footer-shadow").is_some());

    for lines in [-30., 30.] {
        vcx.simulate_event(ScrollEvent {
            position: body.center(),
            delta: ScrollDelta::Lines(point(0., lines)),
            ..Default::default()
        });
        vcx.run_until_parked();
        assert_eq!(vcx.debug_bounds("properties-footer").unwrap(), footer);
        let indicator = if lines < 0. { "properties-footer-no-shadow" } else { "properties-footer-shadow" };
        assert!(vcx.debug_bounds(indicator).is_some(), "shadow should indicate remaining content below");
    }
}

#[gpui_kit::test]
async fn connect_footer_stays_visible_while_scrolling(cx: &mut TestAppContext) {
    use gpui_kit::{ScrollDelta, ScrollEvent, VisualTestContext, point, px, size};

    let tmp = tempfile::tempdir().unwrap();
    let (window, ws) = setup(tmp.path(), cx);
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.open_connect_dialog(None, window, cx));
    }).unwrap();
    let mut vcx = VisualTestContext::from_window(window, cx);
    for (height, indicator) in [
        (1400., "connect-footer-no-shadow"),
        (500., "connect-footer-shadow"),
        (1400., "connect-footer-no-shadow"),
    ] {
        vcx.simulate_resize(size(px(900.), px(height)));
        vcx.run_until_parked();
        let footer = vcx.debug_bounds("connect-footer").unwrap();
        let body = vcx.debug_bounds("connect-body").unwrap();
        assert!(footer.bottom() <= px(height), "buttons must remain visible");
        assert!(body.bottom() <= footer.top(), "fields must not overlap the footer");
        assert!(vcx.debug_bounds(indicator).is_some(), "wrong shadow at height {height}");
        if height == 500. {
            for lines in [-100., 100.] {
                vcx.simulate_event(ScrollEvent {
                    position: body.center(),
                    delta: ScrollDelta::Lines(point(0., lines)),
                    ..Default::default()
                });
                vcx.run_until_parked();
                assert_eq!(vcx.debug_bounds("connect-footer").unwrap(), footer);
                let indicator = if lines < 0. { "connect-footer-no-shadow" } else { "connect-footer-shadow" };
                assert!(vcx.debug_bounds(indicator).is_some());
            }
        }
    }
}

#[gpui_kit::test]
async fn filter_search_and_dual_pane(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir_all(root.join("a/b")).unwrap();
    fs::create_dir(root.join("dest")).unwrap();
    fs::write(root.join("a/b/needle.md"), "hay\nfind the NEEDLE here").unwrap();
    fs::write(root.join("a/other.md"), "nothing").unwrap();
    fs::write(root.join("top.txt"), "x").unwrap();

    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["a", "dest", "top.txt"]).await;

    // Typing a query leaves the listing intact until explicitly submitted.
    press(cx, window, &["cmd-f"]);
    cx.simulate_input(window, "to");
    cx.run_until_parked();
    wait_for_names(cx, window, &ws, &["a", "dest", "top.txt"]).await;
    cx.update(|cx| {
        let pane = ws.read(cx).pane().read(cx);
        assert!(pane.filter.is_empty());
        assert!(pane.search.is_none());
    });
    press(cx, window, &["enter"]);
    wait_for_names(cx, window, &ws, &["top.txt"]).await;

    // Recursive content search.
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            let mut q = ws.default_query(root.clone());
            q.content = Some(rile_services::search::ContentMatch { pattern: "needle".into(), regex: false, case_sensitive: false });
            ws.run_search(q, window, cx);
        })
    })
    .unwrap();
    wait_for_names(cx, window, &ws, &["needle.md"]).await;
    wait_until(cx, "search finished", |cx| ws.read(cx).pane().read(cx).search.as_ref().is_some_and(|s| !s.running));

    // Escape twice: clear selection, then leave search results.
    press(cx, window, &["escape", "escape"]);
    wait_for_names(cx, window, &ws, &["a", "dest", "top.txt"]).await;

    // Dual pane: other pane goes to "dest", F5 copies the selection there.
    press(cx, window, &["cmd-shift-d"]);
    assert!(cx.update(|cx| ws.read(cx).dual));
    let other = cx.update(|cx| ws.read(cx).panes[1].clone());
    cx.update(|cx| other.update(cx, |p, cx| p.navigate(Location::Dir(root.join("dest")), cx)));
    let first = cx.update(|cx| ws.read(cx).panes[0].clone());
    cx.update(|cx| first.update(cx, |p, cx| p.cursor_to(2, false, cx)));
    press(cx, window, &["f5"]);
    assert!(!root.join("dest/top.txt").exists());
    press(cx, window, &["escape"]);
    assert!(!root.join("dest/top.txt").exists());
    press(cx, window, &["f5", "enter"]);
    wait_until(cx, "copied to other pane", |_| root.join("dest/top.txt").exists());
    assert!(root.join("top.txt").exists());

    // Tab switches the active pane.
    press(cx, window, &["tab"]);
    assert_eq!(cx.update(|cx| ws.read(cx).active_pane), 1);

    // Dropping files onto a folder moves them (same filesystem).
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.transfer(vec![root.join("top.txt")], root.join("a"), false, window, cx))
    })
    .unwrap();
    wait_until(cx, "moved by drop", |_| root.join("a/top.txt").exists() && !root.join("top.txt").exists());
}

#[gpui_kit::test]
async fn dual_pane_move_requires_confirmation(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let dest = root.join("dest");
    fs::create_dir(&dest).unwrap();
    fs::write(root.join("file.txt"), "keep me").unwrap();
    let (window, ws) = setup_with(&root, "update_check_on_start = false\nplugins_enabled = false\ndual_pane = true\n", None, cx);
    wait_for_names(cx, window, &ws, &["dest", "file.txt"]).await;
    let panes = cx.update(|cx| ws.read(cx).panes.clone());
    cx.update(|cx| {
        panes[1].update(cx, |p, cx| p.navigate(Location::Dir(dest.clone()), cx));
        panes[0].update(cx, |p, cx| p.cursor_to(1, false, cx));
    });
    press(cx, window, &["f6"]);
    assert!(cx.update_window(window, |_, window, cx| window.has_active_dialog(cx)).unwrap());
    assert!(root.join("file.txt").exists());
    assert!(!dest.join("file.txt").exists());
    press(cx, window, &["escape"]);
    assert!(root.join("file.txt").exists());
    press(cx, window, &["f6", "enter"]);
    wait_until(cx, "confirmed move", |_| dest.join("file.txt").exists() && !root.join("file.txt").exists());
}

#[gpui_kit::test]
async fn wasm_plugin_commands_and_preview(cx: &mut TestAppContext) {
    let wasm = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/hello/target/wasm32-wasip2/release/rile_plugin_hello.wasm");
    if !wasm.exists() {
        eprintln!("SKIPPED: build plugins/hello for wasm32-wasip2 first");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("data.csv"), "name,qty\napple,3\nbanana,12\n").unwrap();
    let (window, ws) = setup_with(&root, "update_check_on_start = false\nfavorites = []\n", Some(&wasm), cx);
    wait_for_names(cx, window, &ws, &["data.csv"]).await;
    wait_until(cx, "plugin loaded", |cx| !ws.read(cx).plugins.infos.is_empty());

    let commands = cx.update(|cx| ws.read(cx).plugin_commands(Some(root.clone()), vec![root.join("data.csv")]));
    let copy = commands.iter().find(|c| c.2 == "Copy file names").expect("plugin command listed").clone();

    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.run_plugin_command(&copy.0, &copy.1, Some(root.clone()), vec![root.join("data.csv")], window, cx))
    })
    .unwrap();
    wait_until(cx, "clipboard from plugin", |cx| {
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref() == Some("data.csv")
    });

    // The plugin's CSV previewer feeds Quick Look.
    press(cx, window, &["down", "space"]);
    wait_until(cx, "plugin csv preview", |cx| {
        ws.read(cx).preview.loaded.as_ref().is_some_and(|(_, loaded, lines)| {
            matches!(**loaded, crate::workspace::preview::Loaded::Plugin(_)) && lines.iter().any(|l| l.contains("banana"))
        })
    });
}

#[gpui_kit::test]
async fn dual_pane_starts_with_left_active(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("f"), "").unwrap();
    let (window, ws) = setup_with(&root, "update_check_on_start = false\nplugins_enabled = false\ndual_pane = true\n", None, cx);
    wait_for_names(cx, window, &ws, &["f"]).await;
    let (active, flags) = cx.update(|cx| {
        let ws = ws.read(cx);
        (ws.active_pane, ws.panes.iter().map(|p| p.read(cx).active).collect::<Vec<_>>())
    });
    assert_eq!((active, flags), (0, vec![true, false]));
}

#[gpui_kit::test]
async fn backspace_navigates_only_the_active_pane(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let child = root.join("child");
    fs::create_dir(&child).unwrap();
    let (window, ws) = setup_with(&root, "update_check_on_start = false\nplugins_enabled = false\ndual_pane = true\n", None, cx);
    wait_for_names(cx, window, &ws, &["child"]).await;
    let panes = cx.update(|cx| ws.read(cx).panes.clone());
    cx.update(|cx| {
        for pane in &panes {
            pane.update(cx, |p, cx| p.navigate(Location::Dir(child.clone()), cx));
        }
    });
    press(cx, window, &["backspace"]);
    assert_eq!(cx.update(|cx| panes[0].read(cx).location.clone()), Location::Dir(root.clone()));
    assert_eq!(cx.update(|cx| panes[1].read(cx).location.clone()), Location::Dir(child.clone()));
    press(cx, window, &["tab", "backspace"]);
    assert_eq!(cx.update(|cx| panes[1].read(cx).location.clone()), Location::Dir(root.clone()));
    // Backspace in the filter edits text instead of navigating history.
    let modifier = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
    press(cx, window, &[&format!("{modifier}-f"), "a", "b", "backspace"]);
    assert_eq!(cx.update(|cx| ws.read(cx).search_input.read(cx).value().to_string()), "a");
    assert_eq!(cx.update(|cx| panes[1].read(cx).location.clone()), Location::Dir(root));
}

#[gpui_kit::test]
async fn dual_pane_only_allows_list_view(cx: &mut TestAppContext) {
    use rile_core::settings::ViewKind;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &[]).await;
    press(cx, window, &["cmd-2", "cmd-shift-d"]);
    assert!(cx.update(|cx| ws.read(cx).all_panes().iter().all(|p| p.read(cx).view == ViewKind::List)));
    press(cx, window, &["cmd-2", "cmd-3", "tab", "cmd-2", "cmd-3"]);
    assert!(cx.update(|cx| ws.read(cx).all_panes().iter().all(|p| p.read(cx).view == ViewKind::List)));
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.open_tab(Location::Dir(root.clone()), window, cx))).unwrap();
    assert!(cx.update(|cx| ws.read(cx).all_panes().iter().all(|p| p.read(cx).view == ViewKind::List)));
    assert_eq!(cx.update(|cx| ws.read(cx).settings.default_view), ViewKind::Grid);
    press(cx, window, &["cmd-shift-d"]);
    assert_eq!(cx.update(|cx| ws.read(cx).pane().read(cx).view), ViewKind::Grid);
    press(cx, window, &["cmd-3"]);
    assert_eq!(cx.update(|cx| ws.read(cx).pane().read(cx).view), ViewKind::Columns);
}

#[gpui_kit::test]
async fn drive_selector_shortcuts_target_each_pane(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let (window, ws) = setup_with(&root, "update_check_on_start = false\nplugins_enabled = false\ndual_pane = true\n", None, cx);
    wait_for_names(cx, window, &ws, &[]).await;
    let modifier = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
    for (key, slot) in [("f2", 1), ("f1", 0)] {
        press(cx, window, &[&format!("{modifier}-{key}")]);
        assert_eq!(cx.update(|cx| ws.read(cx).drive_menu.as_ref().map(|(slot, _)| *slot)), Some(slot));
        assert_eq!(cx.update(|cx| ws.read(cx).active_pane), slot);
        press(cx, window, &["escape"]);
        assert!(cx.update(|cx| ws.read(cx).drive_menu.is_none()));
    }
    let drive = root.join("mounted-drive");
    {
        use gpui_kit::{Modifiers, MouseButton, VisualTestContext};
        let mut vcx = VisualTestContext::from_window(window, cx);
        vcx.run_until_parked();
        let button = vcx.debug_bounds("drive-selector-0").expect("left drive selector").center();
        vcx.simulate_mouse_down(button, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(button, MouseButton::Left, Modifiers::none());
        vcx.run_until_parked();
    }
    assert_eq!(cx.update(|cx| ws.read(cx).drive_menu.as_ref().map(|(slot, _)| *slot)), Some(0));
    press(cx, window, &["escape"]);
    fs::create_dir(&drive).unwrap();
    cx.update(|cx| ws.update(cx, |ws, cx| {
        ws.volumes = vec![rile_core::places::Volume {
            name: "Test drive".into(), mount_point: drive.clone(),
            total: 100, available: 50, removable: true,
        }];
        cx.notify();
    }));
    press(cx, window, &[&format!("{modifier}-f2"), "down", "enter"]);
    assert_eq!(cx.update(|cx| ws.read(cx).panes[1].read(cx).location.clone()), Location::Dir(drive));
    assert_eq!(cx.update(|cx| ws.read(cx).panes[0].read(cx).location.clone()), Location::Dir(root));
    assert!(cx.update(|cx| ws.read(cx).drive_menu.is_none()));
}

/// Regression: dialogs built inside a workspace action must not read the
/// workspace entity (gpui panics on re-entrant reads).
#[gpui_kit::test]
async fn dialogs_open_from_shortcuts(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("notes.txt"), "hello").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["notes.txt"]).await;
    let dialog_open = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| window.has_active_dialog(cx)).unwrap()
    };
    let close = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| window.close_all_dialogs(cx)).unwrap();
        cx.run_until_parked();
    };
    for keys in [&["cmd-,"][..], &["cmd-shift-f"], &["cmd-/"], &["down", "f2"]] {
        press(cx, window, keys);
        assert!(dialog_open(cx), "no dialog after {keys:?}");
        close(cx);
    }
    // Properties render in the Quick Look card instead of a dialog.
    press(cx, window, &["cmd-i"]);
    assert!(!dialog_open(cx));
    assert!(cx.update(|cx| ws.read(cx).preview.properties_only));
    // Settings and search form a second time (reuses the cached search form).
    press(cx, window, &["cmd-shift-f"]);
    assert!(dialog_open(cx));
}

/// Regression: dropping onto a folder in the same pane used to re-enter the
/// pane entity (resolving the drag selection) and abort the app.
#[gpui_kit::test]
async fn drag_file_onto_folder_in_same_pane(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, MouseButton, VisualTestContext};
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("a.txt"), "x").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["sub", "a.txt"]).await;

    let mut vcx = VisualTestContext::from_window(window, cx);
    vcx.run_until_parked();
    let from = vcx.debug_bounds("entry-a.txt").expect("a.txt row").center();
    let to = vcx.debug_bounds("entry-sub").expect("sub row").center();
    vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    for i in 1..=6 {
        let f = i as f32 / 6.;
        let p = gpui_kit::point(from.x + (to.x - from.x) * f, from.y + (to.y - from.y) * f);
        vcx.simulate_mouse_move(p, MouseButton::Left, Modifiers::none());
    }
    vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    wait_until(cx, "a.txt moved into sub", |_| root.join("sub/a.txt").exists() && !root.join("a.txt").exists());
}

/// Exercise the real row -> workspace -> native boundary, not just the payload
/// resolver. Internal moves must stay internal, and each edge hands off once.
#[cfg(any(target_os = "macos", windows))]
#[gpui_kit::test]
async fn external_drag_handoff_at_every_window_edge(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, MouseButton, VisualTestContext, point, px};
    use crate::native_drag::Requests;

    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("a.txt"), "x").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["sub", "a.txt"]).await;
    press(cx, window, &["cmd-a"]);

    let mut vcx = VisualTestContext::from_window(window, cx);
    vcx.run_until_parked();
    let from = vcx.debug_bounds("entry-a.txt").unwrap().center();
    let size = vcx.update(|window, _| window.viewport_size());
    for (index, outside) in [
        point(px(-10.), from.y),
        point(size.width + px(10.), from.y),
        point(from.x, px(-10.)),
        point(from.x, size.height + px(10.)),
    ].into_iter().enumerate() {
        vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_move(from + point(px(15.), px(0.)), MouseButton::Left, Modifiers::none());
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| cx.has_active_drag()));
        assert_eq!(vcx.update(|_, cx| cx.default_global::<Requests>().0.len()), index);

        vcx.simulate_mouse_move(outside, MouseButton::Left, Modifiers::none());
        assert!(!vcx.update(|_, cx| cx.has_active_drag()), "native handoff clears internal drag");
        // A later move or release must not export or perform an internal drop again.
        vcx.simulate_mouse_move(outside, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let requests = &cx.global::<Requests>().0;
            assert_eq!(requests.len(), index + 1);
            assert_eq!(requests[index], vec![root.join("sub"), root.join("a.txt")]);
        });
    }
    assert!(root.join("a.txt").exists());
    assert!(root.join("sub").is_dir());
}

/// Native payloads include directory metadata and the full selection, rather
/// than just the row under the mouse.
#[gpui_kit::test]
async fn external_drag_payload_includes_selected_files_and_folders(cx: &mut TestAppContext) {
    use crate::pane::DraggedFiles;
    use gpui_kit::{ExternalDragPayload, FileDragPaths};
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("a.txt"), "x").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["sub", "a.txt"]).await;

    press(cx, window, &["cmd-a"]);
    cx.update(|cx| {
        let drag = DraggedFiles {
            source: ws.read(cx).pane().downgrade(),
            conn: None,
            path: root.join("a.txt"),
            set: None,
        };
        assert_eq!(drag.external_payload(cx), Some(ExternalDragPayload::Files(FileDragPaths::new([
            (root.join("sub"), true), (root.join("a.txt"), false),
        ]))));
    });
    assert!(root.join("a.txt").exists(), "handoff must not delete source files");
}

#[gpui_kit::test]
async fn external_drag_payload_only_exports_local_dragged_entries(cx: &mut TestAppContext) {
    use crate::pane::DraggedFiles;
    use gpui_kit::{ExternalDragPayload, FileDragPaths};
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    fs::write(root.join("b.txt"), "b").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["a.txt", "b.txt"]).await;
    press(cx, window, &["home"]);
    cx.update(|cx| {
        let source = ws.read(cx).pane().downgrade();
        let mut drag = DraggedFiles { source, conn: None, path: root.join("b.txt"), set: None };
        let expected = Some(ExternalDragPayload::Files(FileDragPaths::new([(root.join("b.txt"), false)])));
        assert_eq!(drag.external_payload(cx), expected, "unselected row must not export another selection");
        drag.path = root.join("a.txt");
        assert_eq!(drag.external_payload(cx), Some(ExternalDragPayload::Files(FileDragPaths::new([(root.join("a.txt"), false)]))));
        drag.conn = Some("remote".into());
        assert_eq!(drag.external_payload(cx), None, "remote paths are not local files");
        drag.conn = None;
        drag.path = root.join("missing.txt");
        assert_eq!(drag.external_payload(cx), None, "stale rows must not export an empty payload");
    });
}

#[gpui_kit::test]
async fn trackpad_swipe_navigates_history(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, VisualTestContext, point, px};
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("dir")).unwrap();
    // Enough files that the folder's list can scroll.
    let inner: Vec<String> = (0..200).map(|i| format!("f{i:03}.txt")).collect();
    let inner: Vec<&str> = inner.iter().map(String::as_str).collect();
    for name in &inner {
        fs::write(root.join("dir").join(name), "").unwrap();
    }
    fs::write(root.join("a.txt"), "").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["dir", "a.txt"]).await;
    let pane = cx.update(|cx| ws.read(cx).pane().clone());
    cx.update(|cx| pane.update(cx, |p, cx| p.navigate(Location::Dir(root.join("dir")), cx)));
    wait_for_names(cx, window, &ws, &inner).await;

    // Two fingers sliding `dx` per step over the file list, then lifting.
    let swipe = |cx: &mut TestAppContext, dx: f32, dy: f32| {
        let mut vcx = VisualTestContext::from_window(window, cx);
        let at = vcx.update(|window, _| {
            let s = window.viewport_size();
            point(s.width * 0.6, s.height * 0.5)
        });
        let event = |phase, dx: f32, dy: f32| ScrollEvent {
            position: at,
            delta: ScrollDelta::Pixels(point(px(dx), px(dy))),
            modifiers: Modifiers::none(),
            touch_phase: phase,
            source: ScrollSource::Pointer,
        };
        vcx.simulate_event(event(TouchPhase::Started, 0., 0.));
        for _ in 0..12 {
            vcx.simulate_event(event(TouchPhase::Moved, dx, dy));
        }
        vcx.simulate_event(event(TouchPhase::Ended, 0., 0.));
        vcx.executor().advance_clock(Duration::from_millis(400));
        vcx.run_until_parked();
        // The trackpad's momentum keeps coming after the fingers lift.
        for _ in 0..20 {
            vcx.simulate_event(event(TouchPhase::Moved, dx, dy));
        }
        vcx.run_until_parked();
    };

    // A short nudge springs back, and a vertical swipe only scrolls.
    swipe(cx, 2., 0.);
    swipe(cx, 2., 120.);
    wait_for_names(cx, window, &ws, &inner).await;
    // Fingers to the right go back, to the left go forward.
    swipe(cx, 120., 0.);
    wait_for_names(cx, window, &ws, &["dir", "a.txt"]).await;
    swipe(cx, -120., 0.);
    wait_for_names(cx, window, &ws, &inner).await;
    // ...without that momentum scrolling the page that slid in.
    let offset = cx.update(|cx| pane.read(cx).scroll.0.borrow().base_handle.offset());
    assert_eq!(offset.y, px(0.), "momentum scrolled the list");
}

#[gpui_kit::test]
async fn rubber_band_new_file_and_mouse_navigation(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, MouseButton, NavigationDirection, VisualTestContext, point, px};
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("dir")).unwrap();
    for f in ["a.txt", "b.txt", "c.txt"] {
        fs::write(root.join(f), "").unwrap();
    }
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["dir", "a.txt", "b.txt", "c.txt"]).await;
    let pane = cx.update(|cx| ws.read(cx).pane().clone());

    // Drag from empty space below the rows up to "a.txt": selects a, b, c.
    let mut vcx = VisualTestContext::from_window(window, cx);
    vcx.run_until_parked();
    let a = vcx.debug_bounds("entry-a.txt").unwrap();
    let c = vcx.debug_bounds("entry-c.txt").unwrap();
    let start = point(c.center().x, c.bottom() + px(60.));
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(point(start.x, a.center().y), MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| pane.read(cx).rubber.is_some()), "band visible while dragging");
    vcx.simulate_mouse_up(point(start.x, a.center().y), MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    let mut names: Vec<String> = vcx.update(|_, cx| {
        pane.read(cx).selected_entries().iter().map(|e| e.name.to_string()).collect()
    });
    names.sort();
    assert_eq!(names, ["a.txt", "b.txt", "c.txt"]);
    assert!(vcx.update(|_, cx| pane.read(cx).rubber.is_none()));

    // New file via shortcut, named through the rename dialog.
    press(cx, window, &["cmd-alt-n"]);
    wait_for_names(cx, window, &ws, &["dir", "a.txt", "b.txt", "c.txt", "untitled.txt"]).await;
    cx.simulate_input(window, "notes.md");
    press(cx, window, &["enter"]);
    wait_for_names(cx, window, &ws, &["dir", "a.txt", "b.txt", "c.txt", "notes.md"]).await;

    // Mouse thumb buttons: into "dir" then back and forward.
    cx.update(|cx| pane.update(cx, |p, cx| p.navigate(Location::Dir(root.join("dir")), cx)));
    wait_for_names(cx, window, &ws, &[]).await;
    let mut vcx = VisualTestContext::from_window(window, cx);
    let center = vcx.update(|window, _| {
        let s = window.viewport_size();
        point(s.width * 0.6, s.height * 0.5)
    });
    vcx.simulate_mouse_down(center, MouseButton::Navigate(NavigationDirection::Back), Modifiers::none());
    vcx.run_until_parked();
    wait_for_names(cx, window, &ws, &["dir", "a.txt", "b.txt", "c.txt", "notes.md"]).await;
    let mut vcx = VisualTestContext::from_window(window, cx);
    vcx.simulate_mouse_down(center, MouseButton::Navigate(NavigationDirection::Forward), Modifiers::none());
    vcx.run_until_parked();
    wait_for_names(cx, window, &ws, &[]).await;
}

mod ftp_server {
    use std::sync::Arc;

    use async_trait::async_trait;
    use unftp_core::auth::{AuthenticationError, Authenticator, Credentials, Principal};
    use unftp_sbe_fs::Filesystem;

    pub const USER: &str = "alice";
    pub const PASS: &str = "s3cret";

    #[derive(Debug)]
    struct PasswordAuth;

    #[async_trait]
    impl Authenticator for PasswordAuth {
        async fn authenticate(&self, user: &str, creds: &Credentials) -> Result<Principal, AuthenticationError> {
            if user == USER && creds.password.as_deref() == Some(PASS) {
                Ok(Principal { username: user.into() })
            } else {
                Err(AuthenticationError::BadPassword)
            }
        }
    }

    /// Starts an FTP server serving `root` on a free localhost port.
    pub fn start(root: std::path::PathBuf) -> u16 {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
            rt.block_on(async move {
                let server = libunftp::ServerBuilder::with_authenticator(
                    Box::new(move || Filesystem::new(root.clone()).unwrap()),
                    Arc::new(PasswordAuth),
                )
                .passive_ports(40000..=49999)
                .build()
                .unwrap();
                server.listen(format!("127.0.0.1:{port}")).await.unwrap();
            });
        });
        for _ in 0..200 {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return port;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        panic!("ftp server didn't start");
    }
}

#[gpui_kit::test]
async fn auto_connect_saved_sources_keeps_current_folder(cx: &mut TestAppContext) {
    let server = tempfile::tempdir().unwrap();
    let port = ftp_server::start(server.path().to_path_buf());
    let local = tempfile::tempdir().unwrap();
    let local_root = dunce::canonicalize(local.path()).unwrap();
    let (window, ws) = setup(&local_root, cx);
    let info = rile_remote::ConnectionInfo {
        id: rile_remote::ConnectionInfo::new_id(),
        name: "Auto-connect FTP".into(),
        protocol: rile_remote::Protocol::Ftp,
        host: "127.0.0.1".into(),
        port,
        username: ftp_server::USER.into(),
        auth: rile_remote::Auth::Password,
        initial_path: None,
    };
    // An already authorized credential, without touching the real keychain.
    crate::remote::register(info.clone(), Some(ftp_server::PASS.into()));
    cx.update(|cx| ws.update(cx, |ws, cx| {
        ws.connections.push(info.clone());
        ws.settings.remote_enabled = false;
        ws.auto_connect_saved(cx);
    }));
    assert!(!crate::remote::is_connected(&info.id));
    cx.update(|cx| ws.update(cx, |ws, cx| {
        ws.settings.remote_enabled = true;
        ws.auto_connect_saved(cx);
        assert!(ws.auto_connecting.contains(&info.id));
    }));
    wait_until(cx, "automatic FTP connection", |_| crate::remote::is_connected(&info.id));
    wait_until(cx, "automatic connection indicator cleared", |cx| ws.read(cx).auto_connecting.is_empty());
    cx.update(|cx| {
        let ws = ws.read(cx);
        assert!(!ws.is_connecting(&info.id));
        assert_eq!(ws.pane().read(cx).location, Location::Dir(local_root));
        assert!(ws.ops.is_empty());
    });
    cx.update(|cx| ws.update(cx, |ws, _| {
        // Authentication alone isn't readiness: keep spinning through metadata.
        ws.remote_capacity.remove(&info.id);
        assert!(ws.is_source_loading(&info.id));
        ws.remote_capacity.insert(info.id.clone(), Some(rile_remote::Capacity { used: 10, total: 100 }));
        assert!(!ws.is_source_loading(&info.id));
        // Unsupported/unavailable capacity also completes the initial fetch.
        ws.remote_capacity.insert(info.id.clone(), None);
        assert!(!ws.is_source_loading(&info.id));
    }));
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| ws.disconnect(&info.id, window, cx));
    }).unwrap();
    assert!(!crate::remote::is_connected(&info.id));
    cx.update(|cx| {
        let ws = ws.read(cx);
        assert!(!ws.remote_capacity.contains_key(&info.id));
        assert!(!ws.is_source_loading(&info.id));
    });

    // Both automatic and manual failures must clear their progress indicators.
    crate::remote::register(info.clone(), Some("incorrect-password".into()));
    cx.update(|cx| ws.update(cx, |ws, cx| {
        ws.auto_connect_saved(cx);
        assert!(ws.is_connecting(&info.id));
    }));
    wait_until(cx, "failed automatic connection indicator cleared", |cx| !ws.read(cx).is_connecting(&info.id));
    assert!(!crate::remote::is_connected(&info.id));
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.connect_only(&info.id, window, cx);
            assert!(ws.is_connecting(&info.id));
        });
    }).unwrap();
    wait_until(cx, "failed manual connection indicator cleared", |cx| !ws.read(cx).is_connecting(&info.id));
    assert!(!crate::remote::is_connected(&info.id));
}

/// End to end over FTP: connect, browse, download, upload, rename, delete,
/// and Quick Look of a remote file.
#[gpui_kit::test]
async fn ftp_browse_transfer_and_edit(cx: &mut TestAppContext) {
    let server = tempfile::tempdir().unwrap();
    let server_root = dunce::canonicalize(server.path()).unwrap();
    fs::create_dir(server_root.join("docs")).unwrap();
    fs::write(server_root.join("hello.txt"), "hello from ftp\nline 2").unwrap();
    let port = ftp_server::start(server_root.clone());

    let local = tempfile::tempdir().unwrap();
    let local_root = dunce::canonicalize(local.path()).unwrap();
    fs::write(local_root.join("up.txt"), "uploaded").unwrap();

    let (window, ws) = setup(&local_root, cx);
    wait_for_names(cx, window, &ws, &["up.txt"]).await;

    let info = rile_remote::ConnectionInfo {
        id: rile_remote::ConnectionInfo::new_id(),
        name: "Test FTP".into(),
        protocol: rile_remote::Protocol::Ftp,
        host: "127.0.0.1".into(),
        port,
        username: ftp_server::USER.into(),
        auth: rile_remote::Auth::Password,
        initial_path: None,
    };
    let conn = info.id.clone();
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.connect(info, Some(ftp_server::PASS.into()), false, window, cx);
            assert!(ws.ops.iter().any(|op| op.connecting_to.as_deref() == Some(conn.as_str())));
        })
    })
    .unwrap();
    wait_for_names(cx, window, &ws, &["docs", "hello.txt"]).await;
    assert!(!cx.update(|cx| ws.read(cx).is_connecting(&conn)));
    let pane = cx.update(|cx| ws.read(cx).pane().clone());
    assert_eq!(cx.update(|cx| pane.read(cx).conn()), Some(conn.clone()));

    // Quick Look streams the head of the remote file.
    cx.update(|cx| pane.update(cx, |p, cx| p.cursor_to(1, false, cx)));
    press(cx, window, &["space"]);
    wait_until(cx, "remote preview", |cx| {
        ws.read(cx).preview.loaded.as_ref().is_some_and(|(_, _, lines)| lines.first().is_some_and(|l| l == "hello from ftp"))
    });
    press(cx, window, &["escape"]);

    // Download hello.txt into the local folder.
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.transfer_between(vec!["/hello.txt".into()], Some(conn.clone()), local_root.clone(), None, true, window, cx)
        })
    })
    .unwrap();
    wait_until(cx, "download", |_| fs::read_to_string(local_root.join("hello.txt")).is_ok_and(|s| s.starts_with("hello from ftp")));

    // Upload up.txt into /docs, then open docs and see it.
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.transfer_between(vec![local_root.join("up.txt")], None, "/docs".into(), Some(conn.clone()), true, window, cx)
        })
    })
    .unwrap();
    wait_until(cx, "upload", |_| server_root.join("docs/up.txt").exists());
    cx.update(|cx| pane.update(cx, |p, cx| p.cursor_to(0, false, cx)));
    press(cx, window, &["enter"]);
    wait_for_names(cx, window, &ws, &["up.txt"]).await;

    // Rename on the server through the rename dialog.
    cx.update(|cx| pane.update(cx, |p, cx| p.cursor_to(0, false, cx)));
    press(cx, window, &["f2"]);
    cx.simulate_input(window, "renamed.txt");
    press(cx, window, &["enter"]);
    wait_until(cx, "remote rename", |_| server_root.join("docs/renamed.txt").exists());
    wait_for_names(cx, window, &ws, &["renamed.txt"]).await;

    // Delete (servers have no trash: always confirms).
    press(cx, window, &["cmd-backspace", "enter"]);
    wait_until(cx, "remote delete", |_| !server_root.join("docs/renamed.txt").exists());
    wait_for_names(cx, window, &ws, &[]).await;

    // Back up to the server root.
    press(cx, window, &["cmd-up"]);

    wait_for_names(cx, window, &ws, &["docs", "hello.txt"]).await;
}

/// Tabs: ⌘T opens the Overview in a new tab with its own history, ⌃Tab
/// cycles, ⌘W closes, and closing the last tab returns it to the Overview.
#[gpui_kit::test]
async fn tabs_open_switch_and_close(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("sub/inner.txt"), "").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["sub"]).await;
    let location = |cx: &mut TestAppContext| cx.update(|cx| ws.read(cx).pane().read(cx).location.clone());
    let tabs = |cx: &mut TestAppContext| cx.update(|cx| (ws.read(cx).slot_tabs().len(), ws.read(cx).active_tab()));

    press(cx, window, &["cmd-t"]);
    assert_eq!(tabs(cx), (2, 1));
    assert_eq!(location(cx), Location::Home);
    // The new tab navigates on its own; the first keeps its folder.
    cx.update(|cx| ws.update(cx, |ws, cx| ws.pane().update(cx, |p, cx| p.navigate(Location::Dir(root.join("sub")), cx))));
    wait_for_names(cx, window, &ws, &["inner.txt"]).await;
    press(cx, window, &["ctrl-tab"]);
    assert_eq!(tabs(cx), (2, 0));
    assert_eq!(location(cx), Location::Dir(root.clone()));
    assert!(!cx.update(|cx| ws.read(cx).pane().read(cx).history.can_go_back()));

    // Close the first tab: the remaining one (inside "sub") becomes active.
    press(cx, window, &["cmd-w"]);
    assert_eq!(tabs(cx), (1, 0));
    assert_eq!(location(cx), Location::Dir(root.join("sub")));
    // The last tab can't close; it goes back to the Overview instead.
    press(cx, window, &["cmd-w"]);
    assert_eq!(tabs(cx), (1, 0));
    assert_eq!(location(cx), Location::Home);

    // ⇧⌘O opens the selected folder in a new tab.
    cx.update(|cx| ws.update(cx, |ws, cx| ws.pane().update(cx, |p, cx| p.navigate(Location::Dir(root.clone()), cx))));
    wait_for_names(cx, window, &ws, &["sub"]).await;
    press(cx, window, &["down", "cmd-shift-o"]);
    assert_eq!(tabs(cx), (2, 1));
    wait_for_names(cx, window, &ws, &["inner.txt"]).await;
}

/// The header toggle opens a second pane and either pane can close it.
#[gpui_kit::test]
async fn dual_pane_header_toggle(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, MouseButton, VisualTestContext};
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &[]).await;

    let mut vcx = VisualTestContext::from_window(window, cx);
    for (selector, expected) in [("dual-pane-toggle-0", true), ("dual-pane-toggle-1", false)] {
        vcx.run_until_parked();
        let toggle = vcx.debug_bounds(selector).expect("dual-pane header toggle").center();
        vcx.simulate_mouse_down(toggle, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(toggle, MouseButton::Left, Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(cx.update(|cx| ws.read(cx).dual), expected);
    }
}

/// Rapid keyboard toggles reverse the slide and settle at the requested width.
#[gpui_kit::test]
async fn sidebar_animation_reverses_and_finishes(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &[]).await;
    let width = cx.update_window(window, |_, window, cx| ws.read(cx).sidebar_display_width(window)).unwrap();

    press(cx, window, &["cmd-shift-s", "cmd-shift-s"]);
    assert!(cx.update(|cx| ws.read(cx).sidebar_visible));
    std::thread::sleep(Duration::from_millis(250));
    let restored = cx.update_window(window, |_, window, cx| ws.read(cx).sidebar_display_width(window)).unwrap();
    assert_eq!(restored, width);

    press(cx, window, &["cmd-shift-s"]);
    std::thread::sleep(Duration::from_millis(250));
    let collapsed = cx.update_window(window, |_, window, cx| ws.read(cx).sidebar_display_width(window)).unwrap();
    assert_eq!(collapsed, 0.);
}

#[gpui_kit::test]
async fn sidebar_header_shadow_tracks_hidden_items(cx: &mut TestAppContext) {
    use gpui_kit::{VisualTestContext, point, px};
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &[]).await;
    let mut vcx = VisualTestContext::from_window(window, cx);
    vcx.update(|_, cx| {
        ws.update(cx, |ws, cx| {
            ws.settings.favorites = (0..40).map(|i| root.join(format!("Favorite {i}"))).collect();
            cx.notify();
        });
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-header-shadow").is_none());

    for (offset, enabled, visible) in [(-40., true, true), (-40., false, false), (-40., true, true), (0., true, false)] {
        vcx.update(|_, cx| {
            ws.update(cx, |ws, cx| {
                assert!(ws.sidebar_scroll.max_offset().y > px(40.));
                ws.sidebar_scroll.set_offset(point(px(0.), px(offset)));
                ws.settings.sidebar_scroll_shadows = enabled;
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let shadow = vcx.debug_bounds("sidebar-header-shadow");
        assert_eq!(shadow.is_some(), visible);
        assert_eq!(vcx.debug_bounds("sidebar-footer-shadow").is_some(), enabled);
        if let Some(shadow) = shadow {
            let header = vcx.debug_bounds("sidebar-header").unwrap();
            assert!((shadow.top() - header.bottom()).abs() < px(1.));
            assert_eq!(shadow.size.height, px(14.));
        }
    }
}

/// The sidebar header toggle hides it; the toolbar toggle brings it back.
#[gpui_kit::test]
async fn sidebar_toggle_button_moves_with_visibility(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, MouseButton, VisualTestContext};
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &[]).await;

    let mut vcx = VisualTestContext::from_window(window, cx);
    vcx.run_until_parked();
    let toggle = vcx.debug_bounds("sidebar-toggle").expect("sidebar toggle").center();
    let header = vcx.debug_bounds("sidebar-header").expect("sidebar header");
    let rail = cx.update_window(window, |_, window, _| {
        crate::views::chrome::width_class(window) == crate::views::chrome::Width::Phone
    }).unwrap();
    if !rail {
        assert!(header.contains(&toggle), "toggle should be beside the logo in the sidebar header");
    }
    vcx.simulate_mouse_down(toggle, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(toggle, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert!(!cx.update(|cx| ws.read(cx).sidebar_visible));

    let toggle = vcx.debug_bounds("sidebar-toggle").expect("toolbar restore toggle").center();
    vcx.simulate_mouse_down(toggle, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(toggle, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert!(cx.update(|cx| ws.read(cx).sidebar_visible));
}

/// The inspector loads real metadata (properties + image dimensions) for
/// the selection, and the sidebar toggles with ⇧⌘S.
#[gpui_kit::test]
async fn inspector_metadata_and_sidebar_toggle(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    // A 3×2 PNG (header is all imagesize needs).
    let png: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 0x49, 0x48, 0x44, 0x52, 0, 0, 0, 3, 0, 0, 0, 2, 8, 6, 0, 0, 0,
    ];
    fs::write(root.join("pic.png"), png).unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["pic.png"]).await;
    assert!(cx.update(|cx| ws.read(cx).settings.show_preview_panel), "inspector is on by default");
    press(cx, window, &["down"]);
    wait_until(cx, "inspector info", |cx| ws.read(cx).preview.info.is_some());
    let (dims, has_props) = cx.update(|cx| {
        let (_, info) = ws.read(cx).preview.info.clone().unwrap();
        (info.dimensions, info.props.is_some())
    });
    assert_eq!(dims, Some((3, 2)));
    assert!(has_props);

    press(cx, window, &["cmd-shift-s"]);
    assert!(!cx.update(|cx| ws.read(cx).sidebar_visible));
    press(cx, window, &["cmd-shift-s"]);
    assert!(cx.update(|cx| ws.read(cx).sidebar_visible));

    // Favorites (folders) moved to ⌃⌘T (⌘T is New Tab); with a file
    // selected, the current folder is added.
    press(cx, window, &["cmd-ctrl-t"]);
    assert!(cx.update(|cx| ws.read(cx).settings.favorites.contains(&root)));
}

/// Overview statistics come from the top level of the places, with
/// modification-date activity for the last seven days.
#[test]
fn overview_stats_from_places() {
    use rile_core::places::{Place, PlaceIcon};
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("folder")).unwrap();
    for name in ["a.png", "b.rs", "c.pdf", "d.zip", "e.bin"] {
        fs::write(root.join(name), "x").unwrap();
    }
    let places = vec![
        Place { name: "Docs".into(), path: root.clone(), icon: PlaceIcon::Documents },
        // Home is skipped (its top level is mostly the other places).
        Place { name: "Home".into(), path: root.clone(), icon: PlaceIcon::Home },
    ];
    let stats = crate::views::home::compute(&places, std::time::SystemTime::now());
    assert_eq!((stats.items, stats.files, stats.folders, stats.places), (6, 5, 1, 1));
    let counts: Vec<usize> = stats.groups.iter().map(|g| g.count).collect();
    assert_eq!(counts, [1, 1, 1, 0, 1, 1]);
    // Everything was just created: all activity is today.
    assert_eq!(stats.activity[6], 6);
    assert_eq!(stats.activity[..6].iter().sum::<usize>(), 0);
}

/// Regression: previews were cached by path alone, so the same path on a
/// different filesystem (local vs a server, or two servers) reused stale
/// content and metadata.
#[gpui_kit::test]
async fn preview_cache_is_keyed_by_connection(cx: &mut TestAppContext) {
    use crate::workspace::preview::Loaded;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("notes.txt"), "local text").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["notes.txt"]).await;
    // Pretend the same path was last previewed on a server.
    cx.update(|cx| {
        ws.update(cx, |ws, _| {
            let path = root.join("notes.txt");
            ws.preview.target = Some(path.clone());
            ws.preview.target_conn = Some("server".into());
            ws.preview.loaded = Some((path, std::sync::Arc::new(Loaded::Error("stale".into())), Default::default()));
            ws.preview.loaded_conn = Some("server".into());
        })
    });
    press(cx, window, &["down"]);
    wait_until(cx, "local preview", |cx| {
        let p = &ws.read(cx).preview;
        p.loaded_conn.is_none() && p.loaded.as_ref().is_some_and(|(_, l, _)| !matches!(**l, Loaded::Error(_)))
    });
    assert!(cx.update(|cx| ws.read(cx).preview.info.is_some()));
}

/// Regression: switching panes left the shared search field showing the
/// other pane's filter.
#[gpui_kit::test]
async fn search_field_follows_active_pane(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    for n in ["apple", "banana"] {
        fs::write(root.join(n), "").unwrap();
    }
    let (window, ws) = setup_with(&root, "update_check_on_start = false\nplugins_enabled = false\ndual_pane = true\n", None, cx);
    wait_for_names(cx, window, &ws, &["apple", "banana"]).await;
    let field = |cx: &mut TestAppContext| cx.update(|cx| ws.read(cx).search_input.read(cx).value().to_string());
    press(cx, window, &["cmd-f"]);
    cx.simulate_input(window, "app");
    cx.run_until_parked();
    assert!(cx.update(|cx| ws.read(cx).pane().read(cx).filter.is_empty()));
    // Existing pane filters still synchronize independently of query typing.
    cx.update(|cx| ws.read(cx).pane().clone().update(cx, |p, cx| p.set_filter("app".into(), cx)));
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.set_active_pane(1, window, cx))).unwrap();
    cx.run_until_parked();
    assert_eq!(field(cx), "");
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.set_active_pane(0, window, cx))).unwrap();
    cx.run_until_parked();
    assert_eq!(field(cx), "app");
}

/// Avoid GPU minification dropping thin vents and aliasing the rack's corners.
#[gpui_kit::test]
fn network_share_rasterizes_at_display_resolution(cx: &mut TestAppContext) {
    for edge in [46., 56.] {
        let source = crate::art::image_for_size(crate::art::Art::NetworkShare, edge);
        assert!(std::sync::Arc::ptr_eq(&source, &crate::art::image_for_size(crate::art::Art::NetworkShare, edge)));
        let rendered = cx.update(|cx| cx.svg_renderer().render_single_frame(source.bytes(), 1.).unwrap());
        let size = rendered.size(0);
        assert_eq!((size.width.0, size.height.0), (edge as i32 * 2, edge as i32 * 2));
    }
}

/// Centering the NAS rack must not change its rounded corners or row details.
#[gpui_kit::test]
fn network_share_preserves_server_rack(cx: &mut TestAppContext) {
    // Only the original style draws both from one rack (others resize it); name it
    // rather than follow the process-wide style, which defaults to another.
    let style = rile_core::settings::SymbolStyle::Current;
    let (nas, server) = cx.update(|cx| {
        let renderer = cx.svg_renderer();
        (
            renderer.render_single_frame(crate::art::image_in(style, crate::art::Art::NetworkShare).bytes(), 1.).unwrap(),
            renderer.render_single_frame(crate::art::image_in(style, crate::art::Art::NearbyServer).bytes(), 1.).unwrap(),
        )
    });
    let size = nas.size(0);
    assert_eq!(size, server.size(0));
    let width = size.width.0 as usize;
    let scale = width / 64;
    let a = nas.as_bytes(0).unwrap();
    let b = server.as_bytes(0).unwrap();
    for y in 22 * scale..59 * scale {
        for x in 8 * scale..48 * scale {
            // The nearby badge (center 43,24, radius 10) covers part of the top units.
            if x.abs_diff(43 * scale).pow(2) + y.abs_diff(24 * scale).pow(2) <= (11 * scale).pow(2) {
                continue;
            }
            let src = (y * width + x) * 4;
            let dst = ((y - 17 * scale / 2) * width + x + 4 * scale) * 4;
            assert_eq!(&a[dst..dst + 4], &b[src..src + 4], "rack pixel at {x},{y}");
        }
    }
}

/// Every symbol style ships a desktop symbol that rasterizes.
#[gpui_kit::test]
fn desktop_symbol_exists_in_every_style(cx: &mut TestAppContext) {
    use rile_core::settings::SymbolStyle;
    let desktops: Vec<_> = SymbolStyle::ALL.iter().map(|style| crate::art::image_in(*style, crate::art::Art::Desktop)).collect();
    cx.update(|cx| {
        let renderer = cx.svg_renderer();
        for (style, image) in SymbolStyle::ALL.iter().zip(&desktops) {
            let frame = renderer.render_single_frame(image.bytes(), 1.).unwrap_or_else(|e| panic!("{style:?} desktop: {e}"));
            assert_eq!(frame.size(0).width.0, 512, "{style:?}");
            // Not an empty drawing, and not the laptop.
            assert!(frame.as_bytes(0).unwrap().chunks(4).any(|p| p[3] > 200), "{style:?} desktop is blank");
            let laptop = renderer.render_single_frame(crate::art::image_in(*style, crate::art::Art::Computer).bytes(), 1.).unwrap();
            assert_ne!(frame.as_bytes(0).unwrap(), laptop.as_bytes(0).unwrap(), "{style:?} desktop equals the laptop");
            let nearby = renderer.render_single_frame(crate::art::image_in(*style, crate::art::Art::NearbyDesktop).bytes(), 1.).unwrap();
            assert_eq!(frame.size(0), nearby.size(0), "{style:?} nearby desktop size");
            assert_ne!(frame.as_bytes(0).unwrap(), nearby.as_bytes(0).unwrap(), "{style:?} nearby desktop lacks its badge");
        }
    });
}

/// This machine's symbol follows the startup check: desktops get the desktop,
/// laptops (and an unfinished check) the laptop.
#[test]
fn this_machine_uses_its_form_factor_symbol() {
    use crate::art::{Art, this_computer_for};
    use rile_remote::peer::DeviceKind;
    assert!(this_computer_for(Some(DeviceKind::Desktop)) == Art::Desktop);
    assert!(this_computer_for(Some(DeviceKind::Laptop)) == Art::Computer);
    assert!(this_computer_for(Some(DeviceKind::Server)) == Art::Computer);
    assert!(this_computer_for(None) == Art::Computer);
}

#[gpui_kit::test]
async fn thumbnail_layout_centers_images_with_padding(cx: &mut TestAppContext) {
    use gpui_kit::{Context, InteractiveElement, IntoElement, Render, RenderImage, VisualTestContext, Window, px, rgba};
    use std::sync::Arc;

    struct ThumbnailView(Arc<RenderImage>, f32);
    impl Render for ThumbnailView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            crate::art::framed_thumbnail(self.0.clone().into(), self.1, rgba(0x3a3f4bff).into())
                .debug_selector(|| "thumbnail-frame".into())
        }
    }

    for edge in [66., 88., 132.] {
        for (width, height) in [(256, 256), (128, 256), (256, 64)] {
            let image = Arc::new(RenderImage::new([image::Frame::new(image::RgbaImage::new(width, height))]));
            let window = cx.add_window(|_, _| ThumbnailView(image, edge));
            let mut vcx = VisualTestContext::from_window(window.into(), cx);
            vcx.run_until_parked();
            let frame = vcx.debug_bounds("thumbnail-frame").unwrap();
            let image = vcx.debug_bounds("thumbnail-image").unwrap();
            let padding = (edge * 0.03).max(2.);
            assert_eq!(frame.size.width, px(edge));
            // GPUI rounds layout edges to physical pixels.
            assert!((f32::from(frame.size.height) - edge * 0.8).abs() <= 1.);
            assert!((f32::from(image.size.width) - (edge - 2. * padding)).abs() <= 1.);
            assert!((f32::from(image.size.height) - (edge * 0.8 - 2. * padding)).abs() <= 1.);
            assert!((f32::from(image.center().x - frame.center().x)).abs() <= 0.5);
            assert!((f32::from(image.center().y - frame.center().y)).abs() <= 0.5);
        }
    }
}

/// Thumbnails are decoded downscaled (not kept at full resolution).
#[test]
fn thumbnails_are_bounded() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("big.png");
    image::RgbaImage::from_pixel(2400, 1200, image::Rgba([10, 20, 30, 255])).save(&path).unwrap();
    let thumb = crate::art::decode_thumbnail(&path, 256).expect("decodes");
    let size = thumb.size(0);
    assert_eq!((size.width.0, size.height.0), (256, 128));
    // Stored as BGRA for gpui.
    assert_eq!(&thumb.as_bytes(0).unwrap()[..4], &[30, 20, 10, 255]);
}

/// The thumbnail quality setting scales the decoded edge, clamped to 10–100%.
#[test]
fn thumbnail_quality_scales_edge() {
    use crate::art::scaled_edge;
    assert_eq!(scaled_edge(256, 100), 256);
    assert_eq!(scaled_edge(256, 50), 128);
    assert_eq!(scaled_edge(256, 0), scaled_edge(256, 10));
    assert_eq!(scaled_edge(256, 255), 256);
    assert_eq!(scaled_edge(128, 10), 16);
}

#[test]
fn free_space_gauge_follows_capacity() {
    use crate::art::FreeSpaceLevel::{self, *};
    for (free, total, expected) in [
        (0, 0, Unknown), (0, 100, Critical), (4, 100, Critical),
        (5, 100, Low), (9, 100, Low), (10, 100, Moderate),
        (24, 100, Moderate), (25, 100, Healthy), (100, 100, Healthy),
        (u64::MAX, u64::MAX, Healthy),
    ] {
        assert_eq!(FreeSpaceLevel::from_capacity(free, total), expected, "{free}/{total}");
    }
    let images = [Unknown, Critical, Low, Moderate, Healthy].map(|level| crate::art::image(crate::art::Art::FreeSpace(level)));
    for (ix, image) in images.iter().enumerate() {
        for other in &images[ix + 1..] {
            assert!(!std::sync::Arc::ptr_eq(image, other));
        }
    }
    assert!(std::sync::Arc::ptr_eq(&images[4], &crate::art::image(crate::art::Art::FreeSpace(Healthy))));
}

/// Regression (P1): Overview and folder headers used window breakpoints, so
/// a dual-pane slot beside the sidebar and inspector got the four-column
/// layout and collapsed. Layout now follows the slot's own width.
#[gpui_kit::test]
async fn overview_layout_follows_slot_width(cx: &mut TestAppContext) {
    use crate::views::home::overview_layout;
    assert_eq!(overview_layout(1300.).metric_cols, 5);
    assert_eq!(overview_layout(1100.).metric_cols, 5);
    assert_eq!(overview_layout(960.).metric_cols, 5);
    assert_eq!(overview_layout(899.).metric_cols, 3);
    assert_eq!(overview_layout(580.).metric_cols, 2);
    assert_eq!(overview_layout(380.).metric_cols, 1);
    assert!(overview_layout(580.).stacked && !overview_layout(1100.).stacked);
    assert_eq!((overview_layout(580.).storage_cols, overview_layout(700.).storage_cols), (1, 2));
    assert_eq!([400., 500., 700., 960., 1300.].map(|w| overview_layout(w).device_cols), [1, 2, 3, 3, 3]);

    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("f"), "").unwrap();
    let (window, ws) = setup_with(&root, "update_check_on_start = false\nplugins_enabled = false\ndual_pane = true\n", None, cx);
    wait_for_names(cx, window, &ws, &["f"]).await;
    press(cx, window, &["cmd-t"]);
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        let ws = ws.read(cx);
        let viewport: f32 = window.viewport_size().width.into();
        let slot = ws.slot_width(0, window);
        let chrome = crate::sidebar::width(ws, window) + if ws.inspector_inline(window) { crate::workspace::inspector_width(window) } else { 0. };
        assert!(slot <= (viewport - chrome) / 2. + 2., "slot {slot} of {viewport}");
        assert!(overview_layout(slot).metric_cols <= overview_layout(viewport).metric_cols);
        if viewport < 1500. {
            assert!(overview_layout(slot).metric_cols <= 2, "slot {slot} of {viewport}");
        }
    })
    .unwrap();
}

/// Glass is limited to native chrome. In-window surfaces must not expose
/// file rows beneath notifications, menus, dialogs or floating panels.
#[gpui_kit::test]
async fn glass_overlay_surfaces_stay_opaque_in_both_themes(cx: &mut TestAppContext) {
    use rile_core::settings::ThemeMode;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let (window, ws) = setup(&root, cx);
    for (mode, glass) in [
        (ThemeMode::Dark, true), (ThemeMode::Light, true),
        (ThemeMode::Dark, false), (ThemeMode::Light, false), (ThemeMode::Dark, true),
    ] {
        cx.update_window(window, |_, window, cx| {
            ws.update(cx, |ws, cx| {
                ws.settings.theme = mode;
                ws.settings.glass = glass;
                ws.settings_changed(window, cx);
            });
            let ch = crate::theme::chrome(cx);
            let (top, bottom) = ch.surface_colors();
            assert_eq!(top.a, 1., "raised surface must be opaque: {mode:?}, glass={glass}");
            assert_eq!(bottom.a, 1.);
            assert_eq!(ch.inspector.a, 1.);
            assert_eq!(ch.statusbar.a, 1.);
            assert_eq!(ch.browser.a, 1.);
            assert_eq!(gpui_kit::component::Theme::global(cx).colors.popover.a, 1.);
            if glass {
                assert_eq!(ch.window.a, 0.);
                assert!(ch.sidebar_top.a < 1.);
                assert!(ch.toolbar_top.a < 1.);
            }
        }).unwrap();
    }
}

#[gpui_kit::test]
async fn glass_tint_and_translucency_apply_only_to_chrome(cx: &mut TestAppContext) {
    use rile_core::settings::ThemeMode;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let (window, ws) = setup(&root, cx);
    for mode in [ThemeMode::Dark, ThemeMode::Light] {
        for translucency in [0, 50, 100, 255] {
            cx.update_window(window, |_, window, cx| {
                ws.update(cx, |ws, cx| {
                    ws.settings.theme = mode;
                    ws.settings.glass = true;
                    ws.settings.glass_hue = 210;
                    ws.settings.glass_translucency = translucency;
                    ws.settings_changed(window, cx);
                });
                let ch = crate::theme::chrome(cx);
                let alpha = 1. - translucency.min(100) as f32 / 100.;
                for tint in [ch.sidebar_top, ch.sidebar_bottom, ch.toolbar_top, ch.toolbar_bottom, ch.tabstrip] {
                    assert!((tint.h - 210. / 360.).abs() < 0.001);
                    assert!((tint.a - alpha).abs() < 0.001);
                }
                assert_eq!(ch.surface_colors().0.a, 1.);
                assert_eq!(ch.browser.a, 1.);
                ws.update(cx, |ws, cx| {
                    ws.settings.glass = false;
                    ws.settings_changed(window, cx);
                });
                let solid = crate::theme::chrome(cx);
                assert_eq!(solid.sidebar_top.a, 1.);
                assert_eq!(solid.toolbar_top.a, 1.);
            }).unwrap();
        }
    }
}

/// Unlocks render above any location without navigating away or stealing
/// keyboard focus, and survive ordinary workspace re-renders.
#[gpui_kit::test]
async fn trophy_unlock_animation_renders_without_changing_location(cx: &mut TestAppContext) {
    use gpui_kit::VisualTestContext;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("keep.txt"), "x").unwrap();
    let (window, ws) = setup_with(&root, "update_check_on_start = false\nplugins_enabled = false\nglass = true\n", None, cx);
    wait_for_names(cx, window, &ws, &["keep.txt"]).await;
    cx.update(|cx| ws.update(cx, |ws, cx| {
        ws.rewards.enqueue([rile_services::rewards::Unlock {
            id: "searches:10".into(), name: "Search detective".into(), detail: "10 searches completed".into(),
        }]);
        cx.notify();
    }));
    let mut vcx = VisualTestContext::from_window(window, cx);
    vcx.run_until_parked();
    let bounds = vcx.debug_bounds("reward-celebration").expect("unlock animation is visible");
    assert!(f32::from(bounds.size.width) > 0.);
    assert!(f32::from(bounds.size.height) > 0.);
    let viewport = vcx.update(|window, _| window.viewport_size());
    let right_gap = f32::from(viewport.width - bounds.origin.x - bounds.size.width);
    let bottom_gap = f32::from(viewport.height - bounds.origin.y - bounds.size.height);
    assert!((16. ..=20.).contains(&right_gap), "notification is aligned right: {right_gap}");
    assert!((31. ..=64.).contains(&bottom_gap), "notification stays above the status bar: {bottom_gap}");
    assert!(f32::from(bounds.origin.y) > f32::from(viewport.height) / 2.);
    vcx.update(|_, cx| {
        assert_eq!(ws.read(cx).pane().read(cx).location, Location::Dir(root));
        ws.update(cx, |_, cx| cx.notify());
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("reward-celebration").is_some());
}

/// The toolbar clears the macOS traffic lights whenever the visible
/// sidebar is narrower than they are (hidden sidebar or the icon rail).
#[test]
fn toolbar_clears_traffic_lights() {
    use crate::views::chrome::{TRAFFIC_LIGHTS_END, toolbar_inset};
    assert_eq!(toolbar_inset(14., 220., true), 14.);
    assert_eq!(toolbar_inset(9., 60., true), TRAFFIC_LIGHTS_END - 60.);
    assert_eq!(toolbar_inset(14., 0., true), TRAFFIC_LIGHTS_END);
    assert_eq!(toolbar_inset(9., 0., false), 9.);
}

/// Sidebar sections reorder (as a drag of one header onto another section
/// does) and the order is saved.
#[gpui_kit::test]
async fn sidebar_sections_reorder_and_persist(cx: &mut TestAppContext) {
    use rile_core::settings::SidebarSection::*;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("f"), "").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["f"]).await;
    let _config = config_lock(); // keep RILE_CONFIG_DIR ours until the reload
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.move_sidebar_section(Favorites, Locations, window, cx)))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| ws.read(cx).settings.sidebar_order()), [Library, Locations, Favorites, Devices, Network, Nearby]);
    let saved = rile_core::settings::Settings::load();
    assert_eq!(saved.sidebar_order(), [Library, Locations, Favorites, Devices, Network, Nearby]);
}

/// Clicking a sidebar section header collapses it (items hidden), clicking
/// again expands it, and the state is saved.
#[gpui_kit::test]
async fn sidebar_sections_collapse_and_persist(cx: &mut TestAppContext) {
    use rile_core::settings::SidebarSection::*;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("f"), "").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["f"]).await;
    let _config = config_lock();
    let toggle = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.toggle_sidebar_section(Library, window, cx))).unwrap();
        cx.run_until_parked();
    };
    toggle(cx);
    assert!(cx.update(|cx| ws.read(cx).settings.sidebar_section_collapsed(Library)));
    assert!(rile_core::settings::Settings::load().sidebar_section_collapsed(Library));
    toggle(cx);
    assert!(!cx.update(|cx| ws.read(cx).settings.sidebar_section_collapsed(Library)));
    assert!(!rile_core::settings::Settings::load().sidebar_section_collapsed(Library));
}

/// Folders the user opens are remembered, and a later search from a parent
/// answers from that memory (verified on disk) before walking.
#[gpui_kit::test]
async fn opened_folders_are_remembered_for_search(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir_all(root.join("sub/deep")).unwrap();
    fs::write(root.join("sub/deep/needle-report.txt"), "").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["sub"]).await;
    let open = |cx: &mut TestAppContext, dir: std::path::PathBuf| {
        cx.update(|cx| ws.update(cx, |ws, cx| ws.pane().update(cx, |p, cx| p.navigate(Location::Dir(dir), cx))))
    };
    open(cx, root.join("sub/deep"));
    wait_for_names(cx, window, &ws, &["needle-report.txt"]).await;

    let mut q = rile_services::search::SearchQuery::new(&root);
    q.name = rile_services::search::NameMatch::Substring("needle".into());
    let hits: Vec<_> = rile_services::index::query(&q).into_iter().map(|e| e.path).collect();
    assert_eq!(hits, [root.join("sub/deep/needle-report.txt")]);

    // The search shows it once (index hit + walk hit are merged).
    open(cx, root.clone());
    wait_for_names(cx, window, &ws, &["sub"]).await;
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.run_search(q.clone(), window, cx))).unwrap();
    wait_until(cx, "search done", |cx| ws.read(cx).pane().read(cx).search.as_ref().is_some_and(|s| !s.running));
    let names: Vec<String> = cx.update(|cx| ws.read(cx).pane().read(cx).entries().iter().map(|e| e.name.to_string()).collect());
    assert_eq!(names, ["needle-report.txt"]);
}

/// Intelligent search shares the main field; empty requests focus it
/// without opening a dialog.
#[gpui_kit::test]
async fn intelligent_search_uses_main_field(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("report.txt"), "").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["report.txt"]).await;

    press(cx, window, &["cmd-f", "shift-enter"]);
    cx.update_window(window, |_, window, cx| {
        assert!(!window.has_active_dialog(cx));
        let input = ws.read(cx).search_input.clone();
        assert!(gpui_kit::Focusable::focus_handle(input.read(cx), cx).is_focused(window));
        assert!(ws.read(cx).pane().read(cx).search.is_none());
    }).unwrap();

    // Disabled AI must not silently run a normal recursive search.
    cx.update(|cx| ws.update(cx, |ws, _| ws.settings.ai_enabled = false));
    cx.simulate_input(window, "report");
    press(cx, window, &["shift-enter"]);
    cx.update(|cx| {
        assert!(ws.read(cx).pane().read(cx).search.is_none());
        assert_eq!(ws.read(cx).search_input.read(cx).value().as_ref(), "report");
    });
    press(cx, window, &["enter"]);
    wait_until(cx, "regular search completes", |cx| {
        ws.read(cx).pane().read(cx).search.as_ref().is_some_and(|s| !s.running)
    });
    wait_for_names(cx, window, &ws, &["report.txt"]).await;
}

/// ⌘K opens the Ask palette with its field focused; ⇧↩ hands the text to
/// intelligent search, Esc returns focus to the pane, and reopening on the
/// same folder keeps the conversation.
#[gpui_kit::test]
async fn ask_palette_opens_and_hands_off_to_search(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("report.txt"), "").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["report.txt"]).await;

    press(cx, window, &["cmd-k"]);
    let palette = cx.update_window(window, |_, window, cx| {
        assert!(window.has_active_dialog(cx));
        let palette = ws.read(cx).ask.clone().expect("palette");
        let input = palette.read(cx).input.clone();
        assert!(gpui_kit::Focusable::focus_handle(input.read(cx), cx).is_focused(window));
        palette
    }).unwrap();

    // Return belongs to the field (it asks); the dialog's own Confirm must
    // not close the palette. Empty, so no model request is made.
    press(cx, window, &["enter"]);
    cx.update_window(window, |_, window, cx| assert!(window.has_active_dialog(cx))).unwrap();

    press(cx, window, &["escape"]);
    cx.update_window(window, |_, window, cx| {
        assert!(!window.has_active_dialog(cx));
        assert!(ws.read(cx).pane().read(cx).focus_handle.is_focused(window));
    }).unwrap();
    cx.update(|cx| assert!(!palette.read(cx).open, "Esc marks the palette closed"));

    // A conversation still working in the background is reopened even from
    // another folder (simulated, so no model runs).
    fs::create_dir(root.join("elsewhere")).unwrap();
    let open = |cx: &mut TestAppContext, dir: std::path::PathBuf| {
        cx.update(|cx| ws.update(cx, |ws, cx| ws.pane().update(cx, |p, cx| p.navigate(Location::Dir(dir), cx))))
    };
    cx.update(|cx| palette.update(cx, |p, _| p.running = true));
    open(cx, root.join("elsewhere"));
    press(cx, window, &["cmd-k"]);
    cx.update(|cx| {
        assert_eq!(ws.read(cx).ask.as_ref().map(|p| p.entity_id()), Some(palette.entity_id()));
        assert!(palette.read(cx).open);
        palette.update(cx, |p, _| p.running = false);
    });
    press(cx, window, &["escape"]);
    open(cx, root.clone());

    press(cx, window, &["cmd-k"]);
    cx.update(|cx| assert_eq!(ws.read(cx).ask.as_ref().map(|p| p.entity_id()), Some(palette.entity_id())));
    cx.simulate_input(window, "reports from last week");
    press(cx, window, &["shift-enter"]);
    cx.update_window(window, |_, window, cx| {
        assert!(!window.has_active_dialog(cx));
        // AI search started in the pane with the palette's text.
        let search = ws.read(cx).pane().read(cx).search.as_ref().map(|s| s.label.to_string());
        assert_eq!(search.as_deref(), Some("AI: \"reports from last week\""));
    }).unwrap();

    // With AI off the palette doesn't open.
    cx.update(|cx| ws.update(cx, |ws, _| ws.settings.ai_enabled = false));
    press(cx, window, &["cmd-k"]);
    cx.update_window(window, |_, window, cx| assert!(!window.has_active_dialog(cx))).unwrap();
}

/// With no model compiled in, errors stay inline in the search results,
/// rather than opening the assistant or running a literal-name search.
#[cfg(not(feature = "ai"))]
#[gpui_kit::test]
async fn intelligent_search_reports_errors_inline(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let (window, ws) = setup(&root, cx);
    press(cx, window, &["cmd-f"]);
    cx.simulate_input(window, "  invoices from last month  ");
    press(cx, window, &["shift-enter"]);
    wait_until(cx, "AI error", |cx| {
        ws.read(cx).pane().read(cx).search.as_ref().is_some_and(|s| !s.running && s.error.is_some())
    });
    cx.update(|cx| {
        let pane = ws.read(cx).pane().read(cx);
        assert_eq!(pane.search.as_ref().unwrap().label.as_ref(), "AI: \"invoices from last month\"");
        assert!(ws.read(cx).search_input.read(cx).value().is_empty());
    });
    cx.update_window(window, |_, window, cx| assert!(!window.has_active_dialog(cx))).unwrap();
}

/// ⌘F focuses the search field on the Overview too, without filtering
/// its results while the user is still composing a query.
#[gpui_kit::test]
async fn cmd_f_focuses_search_on_overview(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("f"), "").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["f"]).await;
    press(cx, window, &["cmd-shift-h"]);
    assert_eq!(cx.update(|cx| ws.read(cx).pane().read(cx).location.clone()), Location::Home);
    press(cx, window, &["cmd-f"]);
    let focused = cx
        .update_window(window, |_, window, cx| {
            let input = ws.read(cx).search_input.clone();
            gpui_kit::Focusable::focus_handle(input.read(cx), cx).is_focused(window)
        })
        .unwrap();
    assert!(focused, "search field not focused on the Overview");
    cx.simulate_input(window, "report");
    cx.run_until_parked();
    assert!(cx.update(|cx| ws.read(cx).pane().read(cx).filter.is_empty()));
    assert_eq!(cx.update(|cx| ws.read(cx).search_input.read(cx).value().to_string()), "report");
}

/// Blank clicks deselect results without dismissing the search, even
/// when nothing was selected before the click.
#[gpui_kit::test]
async fn blank_click_preserves_search_results(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, MouseButton, VisualTestContext, point, px};
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("sub/found.txt"), "").unwrap();
    fs::write(root.join("other.txt"), "").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["sub", "other.txt"]).await;

    for view_key in ["cmd-1", "cmd-2"] {
        press(cx, window, &[view_key, "cmd-f"]);
        cx.simulate_input(window, "found");
        press(cx, window, &["enter"]);
        wait_until(cx, "search finished", |cx| {
            ws.read(cx).pane().read(cx).search.as_ref().is_some_and(|s| !s.running)
        });
        wait_for_names(cx, window, &ws, &["found.txt"]).await;
        let pane = cx.update(|cx| ws.read(cx).pane().clone());
        cx.update(|cx| pane.update(cx, |p, cx| p.cursor_to(0, false, cx)));
        let mut vcx = VisualTestContext::from_window(window, cx);
        vcx.run_until_parked();
        let row = vcx.debug_bounds("entry-found.txt").unwrap();
        let blank = point(row.center().x, row.bottom() + px(60.));
        for _ in 0..2 {
            vcx.simulate_mouse_down(blank, MouseButton::Left, Modifiers::none());
            vcx.simulate_mouse_up(blank, MouseButton::Left, Modifiers::none());
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                let pane = pane.read(cx);
                assert!(pane.selected.is_empty());
                assert!(pane.search.is_some(), "blank click dismissed the search in {view_key}");
                assert_eq!(pane.entries().len(), 1);
                assert_eq!(pane.entries()[0].name.as_ref(), "found.txt");
            });
        }
    }
}

/// Esc stops a running search but keeps what it found; a second Esc
/// clears the search. (The test scheduler runs background work on this
/// thread, so the worker can't block; Esc is dispatched before it runs.)
#[gpui_kit::test]
async fn escape_stops_search_and_keeps_results(cx: &mut TestAppContext) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("found.txt"), "").unwrap();
    fs::write(root.join("late.txt"), "").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["found.txt", "late.txt"]).await;
    let state = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let pane = ws.read(cx).pane().read(cx);
            let names: Vec<String> = pane.entries().iter().map(|e| e.name.to_string()).collect();
            (pane.search.as_ref().map(|s| (s.running, s.stopped)), names)
        })
    };

    // A search that has already found something and is still running.
    let cancel = Arc::new(AtomicBool::new(false));
    let (worker, found, late) = (cancel.clone(), root.join("found.txt"), root.join("late.txt"));
    cx.update(|cx| {
        ws.update(cx, |ws, cx| {
            ws.pane().update(cx, |p, cx| {
                p.start_search("test".into(), cancel.clone(), cx, move |push, _| {
                    push(vec![rile_core::Entry::from_path(found).unwrap()]);
                    // Stops early once told to; otherwise it would find more.
                    if !worker.load(Ordering::Relaxed) {
                        push(vec![rile_core::Entry::from_path(late).unwrap()]);
                    }
                    Ok(())
                })
            })
        })
    });
    // Esc lands before the worker runs: the search stops, the worker sees
    // the flag, and what it found is kept.
    press(cx, window, &["escape"]);
    assert!(cancel.load(Ordering::Relaxed), "worker was told to stop");
    assert_eq!(state(cx), (Some((false, true)), vec!["found.txt".to_string()]));

    // Stopping a search that already shows results keeps them as they are.
    cx.update(|cx| ws.update(cx, |ws, cx| ws.pane().update(cx, |p, _| p.search.as_mut().unwrap().running = true)));
    press(cx, window, &["escape"]);
    assert_eq!(state(cx), (Some((false, true)), vec!["found.txt".to_string()]));

    // Once stopped, Esc clears the search and the folder comes back.
    press(cx, window, &["escape"]);
    wait_for_names(cx, window, &ws, &["found.txt", "late.txt"]).await;
    assert!(cx.update(|cx| ws.read(cx).pane().read(cx).search.is_none()));
}

/// Regression: Enter on a file read the workspace inside its own update and aborted.
#[gpui_kit::test]
async fn enter_on_file_does_not_crash(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("a.txt"), "hello").unwrap();

    let (window, ws) = setup(&root, cx);
    // A bogus default app avoids the test platform's unimplemented
    // open_with_system while still reading the workspace's settings.
    let fake_app = tmp.path().join("Fake.app");
    fs::create_dir(&fake_app).unwrap();
    cx.update(|cx| ws.update(cx, |ws, _| ws.settings.default_apps.insert(".txt".into(), fake_app.clone())));
    wait_for_names(cx, window, &ws, &["Fake.app", "a.txt"]).await;
    press(cx, window, &["down", "down", "enter"]);
    wait_for_names(cx, window, &ws, &["Fake.app", "a.txt"]).await;
}

/// Plugin pages require a deliberate root selection, not an implicit home scan.
#[gpui_kit::test]
async fn plugin_page_waits_for_root_and_shows_scan_progress(cx: &mut TestAppContext) {
    use gpui_kit::VisualTestContext;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let (window, ws) = setup(&root, cx);
    let key = ("test.pages".to_string(), "page".to_string());
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.plugins.pages.push((key.0.clone(), rile_plugins::Page {
                id: key.1.clone(), title: "Test Page".into(), icon: Some("disk".into()),
            }));
            ws.open_plugin_page(&key.0, &key.1, window, cx);
            let session = ws.plugins.sessions.get_mut(&key).unwrap();
            assert!(session.root.is_none(), "opening the page must not inherit the explorer directory");
            // Simulate an explicitly selected root and an in-flight scan.
            session.root = Some(root.clone());
            session.busy = true;
            session.error = Some("Old error must not hide new scan progress".into());
            cx.notify();
        });
    }).unwrap();
    let mut vcx = VisualTestContext::from_window(window, cx);
    vcx.run_until_parked();
    let bounds = vcx.debug_bounds("plugin-page-progress").expect("scan progress is visible");
    assert!(f32::from(bounds.size.height) > 0.);
    vcx.update(|window, cx| ws.update(cx, |ws, cx| {
        let session = ws.plugins.sessions.get_mut(&key).unwrap();
        session.busy = false;
        session.error = None;
        session.view = Some(rile_plugins::PageView { nodes: vec![] });
        ws.open_plugin_page(&key.0, &key.1, window, cx);
        assert_eq!(ws.plugins.sessions[&key].root.as_ref(), Some(&root), "reopening keeps the selected directory");
        cx.notify();
    }));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("plugin-page-progress").is_none(), "progress disappears after completion");
}

/// Opens the analyzer on `root` and waits for the scan to finish.
fn analyze(cx: &mut TestAppContext, window: AnyWindowHandle, ws: &Entity<Workspace>, root: &Path) {
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.analyze_folder(root.to_path_buf(), window, cx))).unwrap();
    for _ in 0..200 {
        cx.run_until_parked();
        if cx.read(|cx| ws.read(cx).space.running.is_none()) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("scan did not finish");
}

fn space_fixture(root: &Path) {
    fs::create_dir_all(root.join("project/node_modules/pkg")).unwrap();
    fs::write(root.join("project/package.json"), "{}").unwrap();
    fs::write(root.join("project/node_modules/pkg/index.js"), vec![1u8; 2_000_000]).unwrap();
    fs::create_dir_all(root.join("media/clips")).unwrap();
    fs::write(root.join("media/clips/a.mov"), vec![1u8; 3_000_000]).unwrap();
    fs::write(root.join("notes.txt"), "hi").unwrap();
}

/// Drilling into bubbles, going back and up are answered from the cached
/// scan: no second scan starts.
#[gpui_kit::test]
async fn space_analyzer_navigates_from_cache(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    space_fixture(&root);
    let (window, ws) = setup(&root, cx);
    analyze(cx, window, &ws, &root);
    let media = root.join("media");
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| {
        assert_eq!(ws.space.scans.len(), 1);
        assert_eq!(ws.pane().read(cx).location, Location::SpaceAnalyzer(Some(root.clone())));
        let generation = ws.space.generation;
        ws.space_navigate(media.clone(), window, cx);
        ws.space_navigate(media.join("clips"), window, cx);
        ws.space_up(&media.join("clips"), window, cx);
        assert_eq!(ws.pane().read(cx).location, Location::SpaceAnalyzer(Some(media.clone())));
        ws.pane().update(cx, |p, cx| p.go_back(cx));
        ws.pane().update(cx, |p, cx| p.go_back(cx));
        assert_eq!(ws.pane().read(cx).location, Location::SpaceAnalyzer(Some(media.clone())));
        assert!(ws.space.running.is_none(), "navigation inside a scan never rescans");
        assert_eq!((ws.space.scans.len(), ws.space.generation), (1, generation));
        // Analyzing a folder inside the scan reuses it, too.
        ws.analyze_folder(root.join("project"), window, cx);
        assert!(ws.space.running.is_none());
        // Leaving and coming back resumes where the user was.
        ws.open_location(Location::Home, window, cx);
        ws.open_space_analyzer(window, cx);
        assert_eq!(ws.pane().read(cx).location, Location::SpaceAnalyzer(Some(root.join("project"))));
    })).unwrap();
}

#[gpui_kit::test]
async fn space_analyzer_selection_and_suggestions(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    space_fixture(&root);
    let (window, ws) = setup(&root, cx);
    analyze(cx, window, &ws, &root);
    cx.update_window(window, |_, _, cx| ws.update(cx, |ws, cx| {
        let scan = ws.space.scan_for(&root).unwrap();
        assert!(scan.suggestions.iter().any(|s| s.path == root.join("project/node_modules")));
        let nm = root.join("project/node_modules");
        ws.toggle_space_selection(nm.join("pkg"), cx);
        ws.toggle_space_selection(nm.clone(), cx);
        assert_eq!(ws.space.selected.len(), 1, "a selected folder subsumes its contents");
        assert!(ws.space.is_selected(&nm.join("pkg/index.js")));
        ws.toggle_space_selection(root.join("media/clips/a.mov"), cx);
        let (paths, bytes) = ws.space.selection();
        assert_eq!(paths.len(), 2);
        assert!(bytes >= 5_000_000);
        ws.toggle_space_group(rile_services::space::SuggestionKind::Developer, &root, cx);
        assert!(!ws.space.selected.contains(&nm), "a fully selected group toggles off");
        ws.toggle_space_group(rile_services::space::SuggestionKind::Developer, &root, cx);
        assert!(ws.space.selected.contains(&nm));
        let library = root.join(if cfg!(windows) { "AppData" } else { "Library" });
        ws.toggle_space_selection(library.clone(), cx);
        assert!(!ws.space.selected.contains(&library), "system-managed folders can't be selected");
    })).unwrap();
}

#[gpui_kit::test]
async fn space_analyzer_layout_fits_wide_and_narrow_windows(cx: &mut TestAppContext) {
    use gpui_kit::{VisualTestContext, px, size};
    use crate::workspace::space::SpaceTab;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    space_fixture(&root);
    let (window, ws) = setup(&root, cx);
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.open_space_analyzer(window, cx))).unwrap();
    {
        let mut vcx = VisualTestContext::from_window(window, cx);
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("space-welcome").is_some(), "start page before any analysis");
    }
    analyze(cx, window, &ws, &root);
    let mut vcx = VisualTestContext::from_window(window, cx);
    for width in [1440., 760., 520.] {
        vcx.simulate_resize(size(px(width), px(1000.)));
        for (tab, selector) in [(SpaceTab::Overview, "space-map"), (SpaceTab::Files, "space-files"), (SpaceTab::Cleanup, "space-cleanup")] {
            vcx.update(|_, cx| ws.update(cx, |ws, cx| { ws.space.tab = tab; cx.notify(); }));
            vcx.run_until_parked();
            let page = vcx.debug_bounds("space-page").unwrap();
            let summary = vcx.debug_bounds("space-summary").expect("summary");
            let body = vcx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} at {width}"));
            for b in [summary, body] {
                assert!(b.left() >= page.left() && b.right() <= page.right() + px(1.), "{selector} overflows at {width}");
            }
        }
        vcx.update(|_, cx| ws.update(cx, |ws, cx| { ws.space.tab = SpaceTab::Overview; ws.space.selected.insert(root.join("notes.txt")); cx.notify(); }));
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("space-action-bar").is_some(), "selection shows the cleanup bar");
        vcx.update(|_, cx| ws.update(cx, |ws, cx| { ws.space.selected.clear(); cx.notify(); }));
    }
}

#[gpui_kit::test]
async fn plugin_root_is_chosen_in_rile_and_cancel_keeps_results(cx: &mut TestAppContext) {
    use gpui_kit::VisualTestContext;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let child = root.join("project");
    fs::create_dir(&child).unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["project"]).await;
    let key = ("test.pages".to_string(), "page".to_string());
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| {
        ws.plugins.pages.push((key.0.clone(), rile_plugins::Page { id: key.1.clone(), title: "Test Page".into(), icon: None }));
        ws.open_plugin_page(&key.0, &key.1, window, cx);
        ws.choose_plugin_root(&key.0, &key.1, window, cx);
        assert!(ws.plugin_root_picker_active());
        assert_eq!(ws.pane().read(cx).location, Location::Dir(root.clone()));
        assert!(ws.plugins.sessions[&key].root.is_none(), "browsing is not confirmation");
    })).unwrap();
    {
        let mut vcx = VisualTestContext::from_window(window, cx);
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("plugin-root-picker").is_some(), "confirmation uses an inline explorer bar, not a system dialog");
        vcx.update(|window, cx| ws.update(cx, |ws, cx| {
            ws.cancel_plugin_root(window, cx);
            assert!(!ws.plugin_root_picker_active());
            assert!(ws.plugins.sessions[&key].root.is_none());
            assert!(matches!(ws.pane().read(cx).location, Location::PluginPage { .. }));
            ws.choose_plugin_root(&key.0, &key.1, window, cx);
        }));
    }
    wait_for_names(cx, window, &ws, &["project"]).await;
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| {
        ws.pane().update(cx, |pane, _| { pane.selected.insert(child.clone()); });
        assert_eq!(ws.plugin_root_picker_path(cx), Some(child.clone()));
        ws.confirm_plugin_root(window, cx);
        assert!(!ws.plugin_root_picker_active());
        assert_eq!(ws.plugins.sessions[&key].root.as_ref(), Some(&child));
        assert!(matches!(ws.pane().read(cx).location, Location::PluginPage { .. }));
    })).unwrap();
}

fn wait_for_backup(cx: &mut TestAppContext, ws: &Entity<Workspace>) {
    for _ in 0..500 {
        cx.run_until_parked();
        if cx.read(|cx| ws.read(cx).backups.running.is_empty()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("backup did not finish");
}

#[cfg(any(target_os = "macos", windows))]
#[gpui_kit::test]
async fn unified_tray_runs_backups_in_the_hidden_workspace(cx: &mut TestAppContext) {
    use rile_backup::{Destination, Schedule};
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let (source, dest) = (root.join("Docs"), root.join("Backup"));
    fs::create_dir(&source).unwrap();
    fs::write(source.join("file.txt"), "first").unwrap();
    let (window, ws) = setup(&root, cx);
    let _guard = config_lock();
    let id = cx.update(|cx| {
        cx.set_global(crate::background::RunningInTray);
        ws.update(cx, |ws, cx| {
            let id = ws.add_backup_job(vec![source.clone()], cx);
            ws.update_backup_job(&id, cx, |job| {
                job.destination = Destination::Local { path: dest.clone() };
                job.schedule = Schedule::Manual;
            });
            id
        })
    });
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    assert!(!visual.simulate_close());
    cx.update(|cx| crate::backup_menu::dispatch(&format!("rile.backup.run:{id}"), cx));
    assert!(cx.read(|cx| ws.read(cx).backups.running.contains_key(&id)));
    wait_for_backup(cx, &ws);
    assert_eq!(fs::read_to_string(dest.join("Docs/file.txt")).unwrap(), "first");
    fs::write(source.join("file.txt"), "updated").unwrap();
    cx.update(|cx| crate::backup_menu::dispatch("rile.backup.all", cx));
    wait_for_backup(cx, &ws);
    assert_eq!(fs::read_to_string(dest.join("Docs/file.txt")).unwrap(), "updated");
    assert_eq!(cx.windows(), vec![window], "tray actions reuse the hidden workspace");
    cx.update(|cx| crate::backup_menu::dispatch(&format!("rile.backup.stop:{id}"), cx));
    assert!(rile_backup::state::job_dir(&id).unwrap().join("cancel").exists());
    cx.update(|cx| crate::backup_menu::dispatch("rile.backup.open", cx));
    assert!(cx.read(|cx| matches!(ws.read(cx).pane().read(cx).location, Location::Backups)));
}

/// A job created in the app backs up incrementally, keeps replaced files as
/// versions, records its history and persists its configuration.
#[gpui_kit::test]
async fn backup_job_runs_incrementally(cx: &mut TestAppContext) {
    use rile_backup::{BackupConfig, Destination, Outcome, Schedule, Trigger};
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let (src, dest) = (root.join("Docs"), root.join("Backup"));
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("a.txt"), "one").unwrap();
    fs::write(src.join("sub/b.txt"), "two").unwrap();
    let (window, ws) = setup(&root, cx);
    let _config = config_lock(); // backups live in RILE_CONFIG_DIR
    let id = cx
        .update_window(window, |_, window, cx| {
            ws.update(cx, |ws, cx| {
                let id = ws.add_backup_job(vec![src.clone()], cx);
                ws.update_backup_job(&id, cx, |j| {
                    j.destination = Destination::Local { path: dest.clone() };
                    j.schedule = Schedule::Manual;
                });
                ws.run_backup(&id, Trigger::Manual, false, window, cx);
                assert!(ws.backups.running.contains_key(&id));
                assert!(ws.ops.iter().all(|op| op.backgrounded), "backups never open the transfer window");
                ws.open_location(Location::Backups, window, cx);
                id
            })
        })
        .unwrap();
    wait_for_backup(cx, &ws);
    assert_eq!(fs::read_to_string(dest.join("Docs/sub/b.txt")).unwrap(), "two");
    let saved = BackupConfig::load();
    assert_eq!(saved.job.len(), 1);
    assert_eq!(saved.job[0].name, "Docs");
    // "Edit" on the page opens Settings → Backups from inside a workspace update.
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| crate::dialogs::open_backup_settings(cx.entity(), ws.settings.clone(), Some(id.clone()), window, cx))
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, _| window.refresh()).unwrap();
    cx.run_until_parked();

    // Change one file: only it is copied, the old copy becomes a version.
    fs::write(src.join("a.txt"), "one, edited").unwrap();
    let f = fs::OpenOptions::new().write(true).open(src.join("a.txt")).unwrap();
    f.set_modified(std::time::SystemTime::now() + Duration::from_secs(5)).unwrap();
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.run_backup(&id, Trigger::Manual, false, window, cx))).unwrap();
    wait_for_backup(cx, &ws);
    let history = cx.read(|cx| ws.read(cx).backups.history(&id).to_vec());
    assert_eq!(history.len(), 2);
    assert_eq!((history[0].outcome.clone(), history[0].copied, history[0].files), (Outcome::Success, 1, 2));
    assert_eq!(fs::read_to_string(dest.join("Docs/a.txt")).unwrap(), "one, edited");
    assert!(dest.join(rile_backup::engine::VERSIONS_DIR).is_dir());
    // Both runs are listed with the finished background jobs.
    assert_eq!(cx.read(|cx| ws.read(cx).finished_jobs.len()), 2);

    cx.update_window(window, |_, _, cx| ws.update(cx, |ws, cx| ws.remove_backup_job(&id, cx))).unwrap();
    assert!(BackupConfig::load().job.is_empty());
    assert!(dest.join("Docs/a.txt").exists(), "deleting a job keeps the backup");
}

fn click_selector(vcx: &mut gpui_kit::VisualTestContext, selector: &'static str) {
    vcx.run_until_parked();
    let at = vcx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} not rendered")).center();
    vcx.simulate_click(at, gpui_kit::Modifiers::default());
    vcx.run_until_parked();
}

/// Restoring and deleting runs from the Backups page go through their
/// confirmation dialogs and act on the real backup.
#[gpui_kit::test]
async fn backups_page_restores_and_deletes_runs(cx: &mut TestAppContext) {
    use rile_backup::{Destination, Schedule, Trigger};
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let (src, dest) = (root.join("Docs"), root.join("Backup"));
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("a.txt"), "one").unwrap();
    fs::write(src.join("b.txt"), "two").unwrap();
    let (window, ws) = setup(&root, cx);
    let _config = config_lock();
    let run_now = |cx: &mut TestAppContext, id: &str| {
        cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.run_backup(id, Trigger::Manual, false, window, cx))).unwrap();
        wait_for_backup(cx, &ws);
    };
    let id = cx
        .update_window(window, |_, window, cx| {
            ws.update(cx, |ws, cx| {
                let id = ws.add_backup_job(vec![src.clone()], cx);
                ws.update_backup_job(&id, cx, |j| {
                    j.destination = Destination::Local { path: dest.clone() };
                    j.schedule = Schedule::Manual;
                });
                ws.open_location(Location::Backups, window, cx);
                id
            })
        })
        .unwrap();
    run_now(cx, &id);
    fs::remove_file(src.join("b.txt")).unwrap();
    run_now(cx, &id);
    let history = cx.read(|cx| ws.read(cx).backups.history(&id).to_vec());
    assert!(history[0].versions.is_some(), "the removed file was kept as a version");

    // Lose a file locally; Restore → "Restore to Original Locations" brings it back.
    fs::remove_file(src.join("a.txt")).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
    click_selector(&mut vcx, "backup-restore-0");
    click_selector(&mut vcx, "choose-1");
    for _ in 0..500 {
        vcx.run_until_parked();
        if src.join("a.txt").exists() && !vcx.read(|cx| ws.read(cx).backup_task_running(&id)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let finished: Vec<String> = vcx.read(|cx| ws.read(cx).finished_jobs.iter().map(|j| format!("{} {:?}", j.label, j.error)).collect());
    assert!(src.join("a.txt").exists(), "restore didn't run: {finished:?}");
    assert_eq!(fs::read_to_string(src.join("a.txt")).unwrap(), "one");
    assert!(!src.join("b.txt").exists(), "files removed before the last backup stay in its versions");

    // Deleting the newest run asks first, then removes it and its versions.
    let version = dest.join(rile_backup::engine::VERSIONS_DIR).join(history[0].versions.clone().unwrap());
    assert!(version.exists());
    click_selector(&mut vcx, "backup-run-delete-0-0");
    assert_eq!(vcx.read(|cx| ws.read(cx).backups.history(&id).len()), 2, "nothing happens before confirming");
    click_selector(&mut vcx, "confirm-ok");
    for _ in 0..500 {
        vcx.run_until_parked();
        if vcx.read(|cx| ws.read(cx).backups.history(&id).len()) == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(vcx.read(|cx| ws.read(cx).backups.history(&id).len()), 1);
    assert!(!version.exists());

    // Deleting the backup with its files removes both job and data.
    vcx.update(|window, cx| ws.update(cx, |ws, cx| ws.delete_backup(&id, true, window, cx)));
    for _ in 0..500 {
        vcx.run_until_parked();
        if vcx.read(|cx| ws.read(cx).backups.config.job.is_empty()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(vcx.read(|cx| ws.read(cx).backups.config.job.is_empty()));
    assert!(!dest.join("Docs").exists());
}

/// Nearby Devices: a paired device's shared folders browse like a server,
/// and an offer from it is accepted through the dialog into the inbox.
#[gpui_kit::test]
async fn nearby_device_browse_and_receive(cx: &mut TestAppContext) {
    use rile_remote::peer::{self, DeviceInfo, LocalDevice, NearbyPeer, Pairing, PeerServer, PeerStore, Share};
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let shared = root.join("Shared");
    fs::create_dir_all(&shared).unwrap();
    fs::write(shared.join("notes.txt"), "from the studio").unwrap();
    let inbox = root.join("Inbox");
    fs::create_dir_all(&inbox).unwrap();
    let gift = root.join("gift.txt");
    fs::write(&gift, "a present").unwrap();

    let (window, ws) = setup(&inbox, cx);
    let ours = PeerStore::open(root.join("our-peer")).unwrap();
    PeerStore::set_app(ours.clone());

    // The other device, sharing one folder.
    let theirs = PeerStore::open(root.join("their-peer")).unwrap();
    let (tx, their_events) = std::sync::mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let local = LocalDevice {
        info: DeviceInfo { name: "Studio".into(), ..Default::default() },
        shares: vec![Share { name: "Shared".into(), path: shared.clone(), writable: false }],
    };
    let server = PeerServer::start(theirs.clone(), local, 0, move |e| {
        let _ = tx.lock().unwrap().send(e);
    })
    .unwrap();
    let port = server.port();

    // Pair (the other side's user confirms).
    let pairing = Pairing::start(ours.clone(), "127.0.0.1", port, Some(theirs.id())).unwrap();
    match their_events.recv_timeout(TIMEOUT).unwrap() {
        peer::PeerEvent::PairRequest { code, reply, .. } => {
            assert_eq!(code, pairing.code);
            reply.send(true);
        }
        other => panic!("{other:?}"),
    }
    assert!(pairing.finish(true).unwrap());

    let their_id = theirs.id().to_string();
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.nearby.store = Some(ours.clone());
            ws.nearby.trusted = ours.trusted();
            ws.nearby.online = vec![NearbyPeer {
                id: their_id.clone(),
                name: "Studio".into(),
                model: String::new(),
                os: String::new(),
                kind: Default::default(),
                memory: 0,
                host: "127.0.0.1".into(),
                port,
            }];
            assert!(ws.nearby.rows().iter().any(|r| r.paired && r.online.is_some()));
            ws.open_device(&their_id, None, window, cx);
        })
    })
    .unwrap();
    wait_for_names(cx, window, &ws, &["Shared"]).await;
    let pane = cx.update(|cx| ws.read(cx).pane().clone());
    cx.update(|cx| {
        pane.update(cx, |p, cx| p.navigate(Location::Remote { conn: peer::conn_id(&their_id), path: "/Shared".into() }, cx))
    });
    wait_for_names(cx, window, &ws, &["notes.txt"]).await;

    // Backups use a dedicated peer connection and must respect share permissions.
    let source = root.join("BackupSource");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("backup.txt"), "nearby backup").unwrap();
    let backup = rile_backup::BackupJob {
        sources: vec![source],
        destination: rile_backup::Destination::Remote { conn: peer::conn_id(&their_id), path: "/Shared/Backups".into() },
        ..Default::default()
    };
    let run = || {
        rile_backup::run_job_in(
            &backup,
            &root.join("backup-state"),
            rile_backup::Trigger::Manual,
            rile_backup::RunOptions { verify: true },
            &crate::remote::connect_dedicated,
            &std::sync::atomic::AtomicBool::new(false),
            &rile_backup::Progress::default(),
        ).unwrap()
    };
    assert!(matches!(run().outcome, rile_backup::Outcome::Failed(_)), "read-only shares reject backups");
    assert!(!shared.join("Backups").exists());
    server.update(LocalDevice {
        info: DeviceInfo { name: "Studio".into(), ..Default::default() },
        shares: vec![Share { name: "Shared".into(), path: shared.clone(), writable: true }],
    });
    let record = run();
    assert_eq!(record.outcome, rile_backup::Outcome::Success);
    assert_eq!(record.copied, 1);
    assert_eq!(fs::read_to_string(shared.join("Backups/BackupSource/backup.txt")).unwrap(), "nearby backup");
    assert_eq!(run().copied, 0, "unchanged files are not copied again");

    // The Devices page lists the paired device.
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.open_devices(window, cx))).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
    vcx.run_until_parked();
    let key: String = their_id.chars().take(12).collect();
    assert!(vcx.debug_bounds(Box::leak(format!("device-{key}").into_boxed_str())).is_some(), "device card shown");

    // Receiving: the other device offers a file; accept it in the dialog.
    let (tx, our_events) = std::sync::mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let our_server = PeerServer::start(ours.clone(), LocalDevice::default(), 0, move |e| {
        let _ = tx.lock().unwrap().send(e);
    })
    .unwrap();
    let our_port = our_server.port();
    let sender = {
        let (theirs, gift) = (theirs.clone(), gift.clone());
        std::thread::spawn(move || {
            peer::send(&theirs, "127.0.0.1", our_port, None, &[gift], &std::sync::atomic::AtomicBool::new(false), &mut |_, _, _| {})
        })
    };
    let offer = our_events.recv_timeout(TIMEOUT).unwrap();
    vcx.update(|window, cx| {
        ws.update(cx, |ws, cx| {
            ws.settings.nearby.inbox = Some(inbox.clone());
            ws.handle_peer_event(offer, window, cx);
        })
    });
    click_selector(&mut vcx, "choose-0");
    let start = std::time::Instant::now();
    while !inbox.join("gift.txt").exists() {
        vcx.run_until_parked();
        assert!(start.elapsed() < TIMEOUT, "file not received");
        std::thread::sleep(Duration::from_millis(10));
    }
    sender.join().unwrap().unwrap();
    assert_eq!(fs::read_to_string(inbox.join("gift.txt")).unwrap(), "a present");
    // The receive job finishes and the inbox pane shows the file.
    let start = std::time::Instant::now();
    loop {
        vcx.executor().advance_clock(Duration::from_millis(300));
        vcx.run_until_parked();
        let done = vcx.read(|cx| ws.read(cx).finished_jobs.iter().any(|j| j.label.contains("Receiving from") && j.error.is_none()));
        if done {
            break;
        }
        assert!(start.elapsed() < TIMEOUT, "receive job didn't finish");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(server);
    drop(our_server);
}

/// ⌘G opens the Go to Folder dialog prefilled with the current folder;
/// typing a folder jumps there, a file reveals it in its parent, and an
/// unknown path keeps the dialog open.
#[gpui_kit::test]
async fn go_to_path_dialog_jumps_and_reveals(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("sub").join("inner.txt"), "").unwrap();
    fs::write(root.join("a.txt"), "").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["sub", "a.txt"]).await;
    let has_dialog = |cx: &mut TestAppContext| cx.update_window(window, |_, window, cx| window.has_active_dialog(cx)).unwrap();

    // Folder: the prefilled value is selected, so typing replaces it.
    press(cx, window, &["cmd-g"]);
    assert!(has_dialog(cx));
    cx.simulate_input(window, &root.join("sub").display().to_string());
    press(cx, window, &["enter"]);
    assert!(!has_dialog(cx));
    wait_for_names(cx, window, &ws, &["inner.txt"]).await;

    // Unknown path: stays open.
    press(cx, window, &["cmd-g"]);
    cx.simulate_input(window, &root.join("nope").display().to_string());
    press(cx, window, &["enter"]);
    assert!(has_dialog(cx));
    press(cx, window, &["escape"]);
    assert!(!has_dialog(cx));

    // File: opens the parent with the file selected.
    press(cx, window, &["cmd-g"]);
    cx.simulate_input(window, &root.join("a.txt").display().to_string());
    press(cx, window, &["enter"]);
    wait_for_names(cx, window, &ws, &["sub", "a.txt"]).await;
    let sel = cx.update(|cx| ws.read(cx).selection(cx));
    assert_eq!(sel, vec![root.join("a.txt")]);
}


// --- Undo, batch rename, shelf, archives, compare, workspaces ---------------

/// The journal is process-wide and other tests run file operations at the
/// same time, so find this test's record by path instead of relying on ⌘Z
/// picking it.
fn journal_record_for(path: &Path) -> u64 {
    use rile_services::journal::{self, Change};
    journal::list()
        .into_iter()
        .find(|r| r.changes.iter().any(|c| match c {
            Change::Moved { to, .. } => to == path,
            other => other.path() == path,
        }))
        .unwrap_or_else(|| panic!("no history record for {}", path.display()))
        .id
}

#[gpui_kit::test]
async fn undo_redo_a_move_and_open_history(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("a.txt"), "x").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["sub", "a.txt"]).await;

    // Cut a.txt and paste it into sub.
    press(cx, window, &["down", "down", "cmd-x", "home", "enter"]);
    wait_for_names(cx, window, &ws, &[]).await;
    press(cx, window, &["cmd-v"]);
    wait_for_names(cx, window, &ws, &["a.txt"]).await;
    let id = journal_record_for(&root.join("sub/a.txt"));

    let run = |cx: &mut TestAppContext, redo: bool| {
        cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.run_journal(id, redo, window, cx))).unwrap();
    };
    run(cx, false);
    wait_until(cx, "move undone", |_| root.join("a.txt").exists() && !root.join("sub/a.txt").exists());
    run(cx, true);
    wait_until(cx, "move redone", |_| root.join("sub/a.txt").exists() && !root.join("a.txt").exists());

    press(cx, window, &["cmd-alt-z"]);
    assert!(cx.update_window(window, |_, window, cx| window.has_active_dialog(cx)).unwrap(), "history dialog");

}

#[gpui_kit::test]
async fn batch_rename_from_shift_f2(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::write(root.join("IMG_1.jpg"), "1").unwrap();
    fs::write(root.join("IMG_2.jpg"), "2").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["IMG_1.jpg", "IMG_2.jpg"]).await;

    // F2 with several items selected opens batch rename too.
    press(cx, window, &["cmd-a", "f2"]);
    cx.simulate_input(window, "IMG_");
    cx.run_until_parked();
    let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
    click_selector(&mut vcx, "br-go");
    wait_for_names(cx, window, &ws, &["1.jpg", "2.jpg"]).await;
    assert_eq!(fs::read_to_string(root.join("2.jpg")).unwrap(), "2");

    // One history step undoes the whole batch.
    let id = journal_record_for(&root.join("1.jpg"));
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.run_journal(id, false, window, cx))).unwrap();
    wait_for_names(cx, window, &ws, &["IMG_1.jpg", "IMG_2.jpg"]).await;
}

#[gpui_kit::test]
async fn shelf_collects_flies_and_copies_here(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("dest")).unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    fs::write(root.join("b.txt"), "b").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["dest", "a.txt", "b.txt"]).await;

    press(cx, window, &["down", "down", "cmd-alt-a"]);
    press(cx, window, &["down", "cmd-alt-a"]);
    let items = cx.update(|cx| ws.read(cx).shelf.items.clone());
    assert_eq!(items, [root.join("a.txt"), root.join("b.txt")]);

    // The items fly in; afterwards the popup's Copy sends the whole shelf.
    std::thread::sleep(Duration::from_millis(900));
    let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
    click_selector(&mut vcx, "shelf-button");
    assert!(cx.update(|cx| ws.read(cx).shelf.open));
    let badge = vcx.debug_bounds("shelf-count").unwrap();
    let label = vcx.debug_bounds("shelf-count-label").unwrap();
    assert!(badge.contains(&label.origin) && badge.contains(&label.bottom_right()), "the shelf count must fit inside its badge");
    press(cx, window, &["home", "enter"]);
    wait_for_names(cx, window, &ws, &[]).await;
    let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
    click_selector(&mut vcx, "shelf-copy-here");
    wait_for_names(cx, window, &ws, &["a.txt", "b.txt"]).await;
    assert!(root.join("a.txt").exists(), "copy keeps the originals");
    assert!(cx.update(|cx| ws.read(cx).shelf.items.is_empty()), "sending empties the shelf");
}

#[gpui_kit::test]
async fn shelf_inset_list_stays_contained_and_controls_preserve_files(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let paths: Vec<_> = (0..20).map(|i| root.join(format!("a-long-staged-file-name-{i:02}.txt"))).collect();
    for path in &paths {
        fs::write(path, "keep").unwrap();
    }
    let (window, ws) = setup(&root, cx);
    cx.update_window(window, |_, _, cx| ws.update(cx, |ws, cx| {
        ws.shelf.items = paths.clone();
        ws.shelf.open = true;
        cx.notify();
    })).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
    for (width, height) in [(900., 700.), (400., 480.)] {
        vcx.simulate_resize(gpui_kit::size(gpui_kit::px(width), gpui_kit::px(height)));
        vcx.run_until_parked();
        let popup = vcx.debug_bounds("shelf-popup").unwrap();
        let tray = vcx.debug_bounds("shelf-tray").unwrap();
        let list = vcx.debug_bounds("shelf-list").unwrap();
        let row = vcx.debug_bounds("shelf-item-0").unwrap();
        let copy = vcx.debug_bounds("shelf-copy-here").unwrap();
        assert!(tray.origin.x >= popup.origin.x + gpui_kit::px(12.));
        assert!(tray.right() <= popup.right() - gpui_kit::px(12.));
        assert!(row.origin.x > tray.origin.x && row.right() < tray.right(), "rows sit inside the tray");
        assert!(list.size.height <= gpui_kit::px(240.), "long collections scroll instead of growing the popup");
        assert!(popup.origin.y >= gpui_kit::px(0.));
        assert!(popup.contains(&copy.origin) && popup.contains(&copy.bottom_right()), "copy remains visible");
    }
    click_selector(&mut vcx, "shelf-remove-0");
    assert_eq!(cx.update(|cx| ws.read(cx).shelf.items.len()), 19);
    assert!(paths[0].exists(), "removing an item only unstages it");
    click_selector(&mut vcx, "shelf-clear");
    assert!(cx.update(|cx| ws.read(cx).shelf.items.is_empty() && !ws.read(cx).shelf.open));
    assert!(paths.iter().all(|p| p.exists()), "clearing the shelf leaves originals untouched");
}

#[gpui_kit::test]
async fn archives_open_like_folders(cx: &mut TestAppContext) {
    use std::sync::atomic::AtomicBool;
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let src = root.join("src");
    fs::create_dir_all(src.join("inner")).unwrap();
    fs::write(src.join("inner/deep.txt"), "deep").unwrap();
    fs::write(src.join("top.txt"), "top").unwrap();
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    rile_services::archive::compress(&[src.join("inner"), src.join("top.txt")], &work.join("pack.zip"), rile_services::archive::ArchiveFormat::Zip, 6, &AtomicBool::new(false), |_| {}).unwrap();
    let (window, ws) = setup(&work, cx);
    wait_for_names(cx, window, &ws, &["pack.zip"]).await;

    // Enter opens it like a folder, and folders inside open too.
    press(cx, window, &["down", "enter"]);
    wait_for_names(cx, window, &ws, &["inner", "top.txt"]).await;
    press(cx, window, &["down", "enter"]);
    wait_for_names(cx, window, &ws, &["deep.txt"]).await;

    // Copy out with ⌘C, then paste into the folder holding the archive.
    press(cx, window, &["down", "cmd-c", "cmd-up", "cmd-up"]);
    wait_for_names(cx, window, &ws, &["pack.zip"]).await;
    press(cx, window, &["cmd-v"]);
    wait_for_names(cx, window, &ws, &["deep.txt", "pack.zip"]).await;
    assert_eq!(fs::read_to_string(work.join("deep.txt")).unwrap(), "deep");
}

#[gpui_kit::test]
async fn compare_picks_folder_in_rile_and_cancel_restores_location(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let left = root.join("left");
    let right = root.join("right");
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    fs::write(left.join("only.txt"), "left").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["left", "right"]).await;

    for cancel in [true, false] {
        cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| {
            ws.pane().update(cx, |pane, _| {
                pane.selected.clear();
                pane.selected.insert(left.clone());
            });
            ws.compare_folders(&actions::CompareFolders, window, cx);
            assert!(ws.plugin_root_picker_active(), "compare must use Rile, not a system dialog");
            assert_eq!(ws.root_picker_compare_left(), Some(&left));
            ws.open_location(Location::Dir(right.clone()), window, cx);
        })).unwrap();
        wait_for_names(cx, window, &ws, &[]).await;
        let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("plugin-root-picker").is_some());
        click_selector(&mut vcx, if cancel { "plugin-root-cancel" } else { "plugin-root-confirm" });
        cx.update(|cx| {
            let ws = ws.read(cx);
            assert!(!ws.plugin_root_picker_active());
            assert_eq!(ws.pane().read(cx).location, Location::Dir(root.clone()));
        });
        if cancel {
            assert!(!right.join("only.txt").exists());
            wait_for_names(cx, window, &ws, &["left", "right"]).await;
        }
    }
    let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
    let start = std::time::Instant::now();
    while vcx.debug_bounds("cmp-sync").is_none() {
        assert!(start.elapsed() < TIMEOUT, "timed out waiting for comparison");
        std::thread::sleep(Duration::from_millis(10));
        vcx.run_until_parked();
    }
    click_selector(&mut vcx, "cmp-sync");
    wait_until(cx, "picked folder synced", |_| right.join("only.txt").exists());
    assert_eq!(fs::read_to_string(right.join("only.txt")).unwrap(), "left");
}

#[gpui_kit::test]
async fn compare_and_sync_two_folders(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir_all(root.join("left/new")).unwrap();
    fs::create_dir(root.join("right")).unwrap();
    fs::write(root.join("left/new/n.txt"), "n").unwrap();
    fs::write(root.join("left/only.txt"), "o").unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["left", "right"]).await;

    // Two selected folders compare with each other; the default mirror
    // copies what's missing on the right.
    press(cx, window, &["cmd-a"]);
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.compare_folders(&actions::CompareFolders, window, cx))).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    cx.run_until_parked();
    let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
    click_selector(&mut vcx, "cmp-sync");
    wait_until(cx, "synced", |_| root.join("right/new/n.txt").exists() && root.join("right/only.txt").exists());
}

#[gpui_kit::test]
async fn confirmation_focus_defaults_to_execute_and_tab_can_cancel(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let (window, _ws) = setup(tmp.path(), cx);
    let executions = std::rc::Rc::new(std::cell::Cell::new(0));
    for cancel in [true, false] {
        let on_execute = executions.clone();
        cx.update_window(window, |_, window, cx| {
            crate::dialogs::confirm("Execute action?".into(), "Execute", false, window, cx, move |_, _| on_execute.set(on_execute.get() + 1));
        }).unwrap();
        cx.run_until_parked();
        let initial_focus = cx.update_window(window, |_, window, cx| window.focused(cx)).unwrap();
        assert!(initial_focus.is_some());
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
            let button = vcx.debug_bounds("confirm-ok").unwrap();
            let outline = vcx.debug_bounds("confirmation-focus-outline").unwrap();
            assert_eq!(button.left() - outline.left(), gpui_kit::px(4.));
            assert_eq!(outline.right() - button.right(), gpui_kit::px(4.));
            assert_eq!(button.top() - outline.top(), gpui_kit::px(4.));
            assert_eq!(outline.bottom() - button.bottom(), gpui_kit::px(4.));
        }
        if cancel {
            press(cx, window, &["tab"]);
            let moved_focus = cx.update_window(window, |_, window, cx| window.focused(cx)).unwrap();
            assert_ne!(initial_focus, moved_focus, "Tab must move focus away from Execute");
            let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
            let button = vcx.debug_bounds("confirm-cancel").unwrap();
            let outline = vcx.debug_bounds("confirmation-focus-outline").unwrap();
            assert_eq!(button.left() - outline.left(), gpui_kit::px(4.));
        }
        press(cx, window, &["enter"]);
        assert_eq!(executions.get(), usize::from(!cancel), "Enter activates only the focused button");
    }
}

#[gpui_kit::test]
async fn choice_confirmation_focuses_primary_action(cx: &mut TestAppContext) {
    use gpui_kit::component::button::ButtonVariant;
    let tmp = tempfile::tempdir().unwrap();
    let (window, _ws) = setup(tmp.path(), cx);
    let selected = std::rc::Rc::new(std::cell::Cell::new(None));
    let first = selected.clone();
    let primary = selected.clone();
    cx.update_window(window, |_, window, cx| {
        crate::dialogs::choose("Restore?".into(), "Choose where to restore.".into(), false, vec![
            crate::dialogs::Choice::new("Choose folder", ButtonVariant::Secondary, move |_, _| first.set(Some(0))),
            crate::dialogs::Choice::new("Restore", ButtonVariant::Primary, move |_, _| primary.set(Some(1))),
        ], window, cx);
    }).unwrap();
    cx.run_until_parked();
    press(cx, window, &["enter"]);
    assert_eq!(selected.get(), Some(1));
}

#[gpui_kit::test]
async fn updating_workspace_requires_confirmation(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    let child = root.join("project");
    fs::create_dir(&child).unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["project"]).await;
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| {
        ws.save_workspace_as("Project".into(), window, cx);
        ws.open_tab(Location::Dir(child.clone()), window, cx);
    })).unwrap();
    for confirm in [false, true] {
        cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.update_workspace("Project".into(), window, cx))).unwrap();
        assert_eq!(cx.update(|cx| ws.read(cx).settings.workspaces.iter().find(|w| w.name == "Project").unwrap().slots[0].tabs.len()), 1);
        let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
        click_selector(&mut vcx, if confirm { "confirm-ok" } else { "confirm-cancel" });
        assert_eq!(cx.update(|cx| ws.read(cx).settings.workspaces.iter().find(|w| w.name == "Project").unwrap().slots[0].tabs.len()), if confirm { 2 } else { 1 });
    }
}

#[gpui_kit::test]
async fn named_workspaces_save_and_restore_tabs(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("a")).unwrap();
    fs::create_dir(root.join("b")).unwrap();
    let (window, ws) = setup(&root, cx);
    wait_for_names(cx, window, &ws, &["a", "b"]).await;
    cx.update_window(window, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.open_tab(Location::Dir(root.join("a")), window, cx);
            ws.open_tab(Location::Dir(root.join("b")), window, cx);
            ws.save_workspace_as("Project".into(), window, cx);
            // Close everything but one tab, somewhere else.
            ws.close_tab(2, window, cx);
            ws.close_tab(1, window, cx);
            ws.open_location(Location::Home, window, cx);
        })
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| ws.read(cx).slot_tabs().len()), 1);
    cx.update_window(window, |_, window, cx| ws.update(cx, |ws, cx| ws.restore_workspace("Project", window, cx))).unwrap();
    cx.run_until_parked();
    let tabs: Vec<Location> = cx.update(|cx| ws.read(cx).slot_tabs().iter().map(|p| p.read(cx).location.clone()).collect());
    assert_eq!(tabs, [Location::Dir(root.clone()), Location::Dir(root.join("a")), Location::Dir(root.join("b"))]);
    assert_eq!(cx.update(|cx| ws.read(cx).active_tab()), 2);
}

