//! Native macOS Quick Look preview (`QLPreviewPanel`) and remote-open
//! classification helpers for files fetched from an SSH host.

use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::sync::{Mutex, Once};

/// Image extensions that preview cleanly in macOS Quick Look (`QLPreviewPanel`).
pub const PREVIEWABLE_IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "heic", "heif", "ico", "icns",
    "svg", "avif",
];

/// Executable, installer, archive, and macOS bundle/script extensions that
/// should never be auto-launched or silently extracted in `$TMPDIR` via
/// `/usr/bin/open` after downloading from a remote host. They are revealed in
/// Finder (`open -R`) instead.
pub const REVEAL_ONLY_REMOTE_EXTENSIONS: &[&str] = &[
    "app",
    "command",
    "tool",
    "action",
    "workflow",
    "dmg",
    "pkg",
    "mpkg",
    "iso",
    "scpt",
    "scptd",
    "applescript",
    "jar",
    "inetloc",
    "webloc",
    "terminal",
    "mobileconfig",
    "zip",
    "tar",
    "gz",
    "tgz",
    "bz2",
    "xz",
    "7z",
    "rar",
];

/// Returns true when `path` has an image extension suitable for Quick Look preview.
pub fn is_previewable_image(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| PREVIEWABLE_IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Returns true when a remote file should only be revealed in Finder rather
/// than launched via macOS LaunchServices.
pub fn should_reveal_only_remote(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| REVEAL_ONLY_REMOTE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
pub fn reveal_in_finder(path: &Path) -> anyhow::Result<bool> {
    let status = std::process::Command::new("/usr/bin/open")
        .arg("-R")
        .arg(path)
        .status()?;
    Ok(status.success())
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use cocoa::appkit::NSApp;
    use cocoa::base::{id, nil};
    use cocoa::foundation::{NSAutoreleasePool, NSInteger, NSString};
    use objc::declare::ClassDecl;
    use objc::runtime::{Class, Object, Protocol, Sel, BOOL, NO, YES};
    use objc::*;
    use std::collections::HashSet;
    use std::ffi::CString;
    use std::sync::OnceLock;

    struct PreviewState {
        path: PathBuf,
        title: String,
    }

    static CURRENT_PREVIEW: Mutex<Option<PreviewState>> = Mutex::new(None);
    static PATCHED_RESPONDERS: Mutex<Option<HashSet<usize>>> = Mutex::new(None);
    static REGISTER_ONCE: Once = Once::new();

    // Pointer to our singleton `KakuQuickLookController` Objective-C instance.
    // Created once on the main thread and intentionally kept alive for the
    // lifetime of the app.
    struct ControllerPtr(id);
    // SAFETY: only accessed from the AppKit main thread.
    unsafe impl Send for ControllerPtr {}
    unsafe impl Sync for ControllerPtr {}
    static CONTROLLER: OnceLock<ControllerPtr> = OnceLock::new();

    unsafe extern "C" {
        fn class_addMethod(
            cls: *mut Class,
            name: Sel,
            imp: *const std::ffi::c_void,
            types: *const std::os::raw::c_char,
        ) -> BOOL;
    }

    extern "C" fn item_url(_this: &Object, _cmd: Sel) -> id {
        let path = CURRENT_PREVIEW
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|s| s.path.clone()));
        let Some(path) = path else {
            return nil;
        };
        let Some(path_str) = path.to_str() else {
            return nil;
        };
        unsafe {
            let ns_path = NSString::alloc(nil).init_str(path_str).autorelease();
            msg_send![class!(NSURL), fileURLWithPath: ns_path]
        }
    }

    extern "C" fn item_title(_this: &Object, _cmd: Sel) -> id {
        let title = CURRENT_PREVIEW
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|s| s.title.clone()));
        let Some(title) = title else {
            return nil;
        };
        unsafe { NSString::alloc(nil).init_str(&title).autorelease() }
    }

    extern "C" fn number_of_preview_items(_this: &Object, _cmd: Sel, _panel: id) -> NSInteger {
        let has_item = CURRENT_PREVIEW
            .lock()
            .ok()
            .is_some_and(|guard| guard.is_some());
        if has_item {
            1
        } else {
            0
        }
    }

    extern "C" fn preview_item_at_index(
        _this: &Object,
        _cmd: Sel,
        _panel: id,
        index: NSInteger,
    ) -> id {
        if index != 0 {
            return nil;
        }
        unsafe {
            let Some(cls) = Class::get("KakuQuickLookItem") else {
                return nil;
            };
            let item: id = msg_send![cls, new];
            let _: id = msg_send![item, autorelease];
            item
        }
    }

    extern "C" fn accepts_preview_panel_control(_this: &Object, _cmd: Sel, _panel: id) -> BOOL {
        let has_item = CURRENT_PREVIEW
            .lock()
            .ok()
            .is_some_and(|guard| guard.is_some());
        if has_item {
            YES
        } else {
            NO
        }
    }

    extern "C" fn begin_preview_panel_control(_this: &Object, _cmd: Sel, panel: id) {
        if panel == nil {
            return;
        }
        if let Some(controller) = CONTROLLER.get() {
            unsafe {
                let _: () = msg_send![panel, setDataSource: controller.0];
                let _: () = msg_send![panel, setDelegate: controller.0];
            }
        }
    }

    extern "C" fn end_preview_panel_control(_this: &Object, _cmd: Sel, panel: id) {
        if panel == nil {
            return;
        }
        unsafe {
            let _: () = msg_send![panel, setDataSource: nil];
            let _: () = msg_send![panel, setDelegate: nil];
        }
    }

    fn attach_preview_control_to_class(cls: *mut Class) {
        if cls.is_null() {
            return;
        }
        let key = cls as usize;
        let Ok(mut guard) = PATCHED_RESPONDERS.lock() else {
            return;
        };
        let set = guard.get_or_insert_with(HashSet::new);
        if !set.insert(key) {
            return;
        }
        unsafe {
            let accepts_types = CString::new("c@:@").unwrap();
            let void_types = CString::new("v@:@").unwrap();
            class_addMethod(
                cls,
                sel!(acceptsPreviewPanelControl:),
                accepts_preview_panel_control as extern "C" fn(&Object, Sel, id) -> BOOL
                    as *const std::ffi::c_void,
                accepts_types.as_ptr(),
            );
            class_addMethod(
                cls,
                sel!(beginPreviewPanelControl:),
                begin_preview_panel_control as extern "C" fn(&Object, Sel, id)
                    as *const std::ffi::c_void,
                void_types.as_ptr(),
            );
            class_addMethod(
                cls,
                sel!(endPreviewPanelControl:),
                end_preview_panel_control as extern "C" fn(&Object, Sel, id)
                    as *const std::ffi::c_void,
                void_types.as_ptr(),
            );
        }
    }

    fn ensure_registered_on_main_thread() {
        REGISTER_ONCE.call_once(|| {
            let ns_object = class!(NSObject);

            if Class::get("KakuQuickLookItem").is_none() {
                if let Some(mut decl) = ClassDecl::new("KakuQuickLookItem", ns_object) {
                    if let Some(proto) = Protocol::get("QLPreviewItem") {
                        decl.add_protocol(proto);
                    }
                    unsafe {
                        decl.add_method(
                            sel!(previewItemURL),
                            item_url as extern "C" fn(&Object, Sel) -> id,
                        );
                        decl.add_method(
                            sel!(previewItemTitle),
                            item_title as extern "C" fn(&Object, Sel) -> id,
                        );
                    }
                    decl.register();
                }
            }

            if Class::get("KakuQuickLookController").is_none() {
                if let Some(mut decl) = ClassDecl::new("KakuQuickLookController", ns_object) {
                    if let Some(proto) = Protocol::get("QLPreviewPanelDataSource") {
                        decl.add_protocol(proto);
                    }
                    if let Some(proto) = Protocol::get("QLPreviewPanelDelegate") {
                        decl.add_protocol(proto);
                    }
                    unsafe {
                        decl.add_method(
                            sel!(numberOfPreviewItemsInPreviewPanel:),
                            number_of_preview_items as extern "C" fn(&Object, Sel, id) -> NSInteger,
                        );
                        decl.add_method(
                            sel!(previewPanel:previewItemAtIndex:),
                            preview_item_at_index
                                as extern "C" fn(&Object, Sel, id, NSInteger) -> id,
                        );
                    }
                    decl.register();
                }
            }

            if let Some(cls) = Class::get("KakuQuickLookController") {
                let instance: id = unsafe { msg_send![cls, new] };
                let _ = CONTROLLER.set(ControllerPtr(instance));
            }
        });

        // Attach QLPreviewPanelController hooks to both the key window's first
        // responder (NSView/NSWindow) and NSApplication's delegate so AppKit
        // finds our controller immediately in the responder chain.
        unsafe {
            let app = NSApp();
            if app != nil {
                let key_window: id = msg_send![app, keyWindow];
                if key_window != nil {
                    let first_responder: id = msg_send![key_window, firstResponder];
                    if first_responder != nil {
                        let cls: *mut Class = msg_send![first_responder, class];
                        attach_preview_control_to_class(cls);
                    }
                    let win_cls: *mut Class = msg_send![key_window, class];
                    attach_preview_control_to_class(win_cls);
                }
                let delegate: id = msg_send![app, delegate];
                if delegate != nil {
                    let delegate_cls: *mut Class = msg_send![delegate, class];
                    attach_preview_control_to_class(delegate_cls);
                }
            }
        }
    }

    fn ensure_quicklook_framework_loaded() {
        if Class::get("QLPreviewPanel").is_some() {
            return;
        }
        // Fallback in case the linker omitted QuickLookUI due to no direct C
        // symbol references.
        if let Ok(path) =
            CString::new("/System/Library/Frameworks/QuickLookUI.framework/QuickLookUI")
        {
            // SAFETY: dlopen on a standard macOS system framework path.
            unsafe {
                libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_GLOBAL);
            }
        }
    }

    /// Shows `path` in macOS's native Quick Look panel (`QLPreviewPanel`).
    /// Must be called on the AppKit main thread.
    pub fn preview_file_on_main_thread(path: &Path, title: &str) -> anyhow::Result<()> {
        ensure_quicklook_framework_loaded();
        ensure_registered_on_main_thread();
        {
            let mut guard = CURRENT_PREVIEW
                .lock()
                .map_err(|_| anyhow::anyhow!("quick look state lock poisoned"))?;
            *guard = Some(PreviewState {
                path: path.to_path_buf(),
                title: title.to_string(),
            });
        }

        let controller = CONTROLLER
            .get()
            .ok_or_else(|| anyhow::anyhow!("quick look controller unavailable"))?;

        unsafe {
            let pool = NSAutoreleasePool::new(nil);
            let result = (|| {
                let panel_cls = Class::get("QLPreviewPanel")
                    .ok_or_else(|| anyhow::anyhow!("QLPreviewPanel class unavailable"))?;
                let panel: id = msg_send![panel_cls, sharedPreviewPanel];
                if panel == nil {
                    anyhow::bail!("QLPreviewPanel.sharedPreviewPanel returned nil");
                }
                let is_visible: BOOL = msg_send![panel, isVisible];
                if is_visible == YES {
                    let _: () = msg_send![panel, setDataSource: controller.0];
                    let _: () = msg_send![panel, setDelegate: controller.0];
                    let _: () = msg_send![panel, reloadData];
                    let _: () = msg_send![panel, makeKeyAndOrderFront: nil];
                } else {
                    let _: () = msg_send![panel, setDataSource: controller.0];
                    let _: () = msg_send![panel, setDelegate: controller.0];
                    let _: () = msg_send![panel, makeKeyAndOrderFront: nil];
                    let _: () = msg_send![panel, updateController];
                    let _: () = msg_send![panel, reloadData];
                }
                Ok(())
            })();
            pool.drain();
            result
        }
    }
}

/// Shows `path` in macOS's native Quick Look panel (`QLPreviewPanel`).
/// Must be called on the AppKit main thread.
#[cfg(target_os = "macos")]
pub fn preview_file(path: &Path, title: &str) -> anyhow::Result<()> {
    imp::preview_file_on_main_thread(path, title)
}

#[cfg(test)]
mod tests {
    use super::{
        is_previewable_image, should_reveal_only_remote, PREVIEWABLE_IMAGE_EXTENSIONS,
        REVEAL_ONLY_REMOTE_EXTENSIONS,
    };
    use std::path::Path;

    #[test]
    fn image_preview_extensions_match_case_insensitively() {
        assert!(is_previewable_image(Path::new("/tmp/chart.png")));
        assert!(is_previewable_image(Path::new("/tmp/PHOTO.HEIC")));
        assert!(is_previewable_image(Path::new("/tmp/diagram.svg")));
        assert!(is_previewable_image(Path::new("/tmp/anim.webp")));
        assert!(!is_previewable_image(Path::new("/tmp/report.pdf")));
        assert!(!is_previewable_image(Path::new("/tmp/main.rs")));
        assert!(!is_previewable_image(Path::new("/tmp/README")));
    }

    #[test]
    fn dangerous_remote_extensions_are_reveal_only() {
        assert!(should_reveal_only_remote(Path::new("/tmp/evil.command")));
        assert!(should_reveal_only_remote(Path::new("/tmp/Install.PKG")));
        assert!(should_reveal_only_remote(Path::new("/tmp/disk.dmg")));
        assert!(should_reveal_only_remote(Path::new("/tmp/bundle.tar.gz")));
        assert!(should_reveal_only_remote(Path::new("/tmp/archive.zip")));
        assert!(!should_reveal_only_remote(Path::new("/tmp/report.pdf")));
        assert!(!should_reveal_only_remote(Path::new("/tmp/main.py")));
    }

    #[test]
    fn extension_lists_are_lowercase() {
        for ext in PREVIEWABLE_IMAGE_EXTENSIONS
            .iter()
            .chain(REVEAL_ONLY_REMOTE_EXTENSIONS.iter())
        {
            assert!(
                ext.chars().all(|c| !c.is_ascii_uppercase()),
                "extension `{}` should be lowercase",
                ext
            );
        }
    }
}
