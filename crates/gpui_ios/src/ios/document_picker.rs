// Ported from expo/expo packages/expo-document-picker/ios/DocumentPickerModule.swift and DocumentPickingDelegate.swift
// @ 2868d361d10c (expo-document-picker@58.0.5), Copyright (c) 2015-present 650 Industries, Inc. (aka Expo), MIT, see
// LICENSE-EXPO; and tauri-apps/plugins-workspace plugins/dialog/ios/Sources/DialogPlugin.swift (`saveFileDialog`)
// @ c45784b2b197 (v2), Copyright (c) the Tauri Programme within The Commons Conservancy, Apache-2.0.
//! `Platform::prompt_for_paths` / `prompt_for_new_path` as a `UIDocumentPickerViewController`.
//!
//! Open (Expo's `getDocumentAsync`): `forOpeningContentTypes:asCopy:YES`, so the app gets its own copies in its tmp
//! inbox; the filters' UTTypes (gpui_apple's `path_filter_types`), `public.item` with none (Tauri's catch-all).
//! Folders open in place (a folder can't be copied) and get security-scoped access. Save (Tauri's `saveFileDialog`):
//! iOS only exports an existing file, so an empty file with the suggested name is made in tmp, exported as a copy,
//! and the destination the user chose is the answer, with security-scoped access so the app can write it.
//! `open_request` and `export_source` decide on plain values (tested on the host as `ios-pure`).

use gpui::{PathFilter, PathPromptOptions};
use std::path::{Path, PathBuf};

/// What the open picker shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OpenKind {
    /// Files matching these filters, copied into the app (`asCopy`).
    Files(Vec<PathFilter>),
    /// Folders, opened in place.
    Folders,
}

/// The open picker for GPUI's options and filters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenRequest {
    pub kind: OpenKind,
    pub multiple: bool,
}

/// Folders only when only directories are asked for (iOS picks files or folders, not both: files win). No filters is
/// any item: Tauri's `UTType.item` catch-all, as the "*/*" wildcard of Expo's table.
pub(crate) fn open_request(options: &PathPromptOptions, filters: &[PathFilter]) -> OpenRequest {
    let kind = if options.directories && !options.files {
        OpenKind::Folders
    } else if filters.is_empty() {
        OpenKind::Files(vec![PathFilter::new("All files").mime(["*/*"])])
    } else {
        OpenKind::Files(filters.to_vec())
    };
    OpenRequest {
        kind,
        multiple: options.multiple,
    }
}

/// The empty file the save picker exports: the suggested name's last component (Tauri's "file" without one) in its own
/// folder under `tmp`.
pub(crate) fn export_source(tmp: &Path, suggested_name: Option<&str>) -> PathBuf {
    let name = suggested_name
        .and_then(|name| Path::new(name).file_name())
        .map_or_else(|| "file".into(), |name| name.to_os_string());
    tmp.join("parallax-save").join(name)
}

#[cfg(target_os = "ios")]
pub(crate) use native::{DocumentPickerDelegate, present_open, present_save};

#[cfg(target_os = "ios")]
mod native {
    use super::{OpenKind, OpenRequest};
    use anyhow::{Result, anyhow};
    use futures::channel::oneshot;
    use objc2::{
        DefinedClass, MainThreadOnly, define_class, msg_send,
        rc::{Allocated, Retained},
        runtime::ProtocolObject,
    };
    use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSString, NSURL};
    use objc2_ui_kit::{
        UIAdaptivePresentationControllerDelegate, UIDocumentPickerDelegate,
        UIDocumentPickerViewController, UIPresentationController, UIViewController,
    };
    use objc2_uniform_type_identifiers::UTType;
    use std::{cell::RefCell, path::PathBuf};

    /// Gets the picked URLs, or `None` when the picker was cancelled or swiped away.
    type Completion = Box<dyn FnOnce(Option<Vec<Retained<NSURL>>>)>;

    define_class!(
        // Expo's `DocumentPickingDelegate`: the picker's delegate and its presentation controller's.
        #[unsafe(super = NSObject)]
        #[thread_kind = MainThreadOnly]
        #[name = "GPUIDocumentPickerDelegate"]
        #[ivars = RefCell<Option<Completion>>]
        pub(crate) struct DocumentPickerDelegate;

        // SAFETY: the class implements the protocol's methods with the signatures objc2 checks.
        unsafe impl NSObjectProtocol for DocumentPickerDelegate {}

        // SAFETY: the class implements the protocol's methods with the signatures objc2 checks.
        unsafe impl UIDocumentPickerDelegate for DocumentPickerDelegate {
            #[unsafe(method(documentPicker:didPickDocumentsAtURLs:))]
            fn did_pick(&self, _controller: &UIDocumentPickerViewController, urls: &NSArray<NSURL>) {
                self.finish(Some(urls.to_vec()));
            }

            #[unsafe(method(documentPickerWasCancelled:))]
            fn was_cancelled(&self, _controller: &UIDocumentPickerViewController) {
                self.finish(None);
            }
        }

        // SAFETY: the class implements the protocol's methods with the signatures objc2 checks.
        unsafe impl UIAdaptivePresentationControllerDelegate for DocumentPickerDelegate {
            #[unsafe(method(presentationControllerDidDismiss:))]
            fn did_dismiss(&self, _controller: &UIPresentationController) {
                self.finish(None);
            }
        }
    );

    impl DocumentPickerDelegate {
        fn new(completion: Completion, mtm: objc2::MainThreadMarker) -> Retained<Self> {
            let this: Allocated<Self> = Self::alloc(mtm);
            let this = this.set_ivars(RefCell::new(Some(completion)));
            // SAFETY: NSObject's designated initializer on a freshly allocated object.
            unsafe { msg_send![super(this), init] }
        }

        /// Whether its picker is still up (its completion not yet called): a second picker is refused meanwhile.
        pub(crate) fn is_open(&self) -> bool {
            self.ivars().borrow().is_some()
        }

        fn finish(&self, urls: Option<Vec<Retained<NSURL>>>) {
            let completion = self.ivars().borrow_mut().take();
            if let Some(completion) = completion {
                completion(urls);
            }
        }
    }

    /// Presents `picker` over `presenter` with a delegate calling `completion`, which the caller keeps (UIKit holds
    /// delegates weakly).
    fn present(
        presenter: &UIViewController,
        picker: &UIDocumentPickerViewController,
        completion: Completion,
    ) -> Retained<DocumentPickerDelegate> {
        let delegate = DocumentPickerDelegate::new(completion, presenter.mtm());
        picker.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        if let Some(presentation) = picker.presentationController() {
            // SAFETY: the delegate outlives the picker's presentation: the platform state keeps it until the next
            // picker, and UIKit holds it weakly.
            unsafe { presentation.setDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
        }
        presenter.presentViewController_animated_completion(picker, true, None);
        delegate
    }

    fn file_paths(urls: &[Retained<NSURL>], scoped: bool) -> Vec<PathBuf> {
        urls.iter()
            .filter_map(|url| {
                if scoped {
                    // SAFETY: a file URL UIKit just handed over. Access lasts until the app exits: GPUI's answer is a
                    // path, so there is no later point to stop it at.
                    unsafe { url.startAccessingSecurityScopedResource() };
                }
                url.to_file_path()
            })
            .collect()
    }

    pub(crate) fn present_open(
        presenter: &UIViewController,
        request: OpenRequest,
        done_tx: oneshot::Sender<Result<Option<Vec<PathBuf>>>>,
    ) -> Retained<DocumentPickerDelegate> {
        let mtm = presenter.mtm();
        let (types, as_copy) = match &request.kind {
            OpenKind::Files(filters) => (gpui_apple::path_filter_types::content_types(filters), true),
            OpenKind::Folders => {
                let folder = UTType::typeWithIdentifier(&NSString::from_str("public.folder"));
                (NSArray::from_retained_slice(folder.as_slice()), false)
            }
        };
        let picker = UIDocumentPickerViewController::initForOpeningContentTypes_asCopy(
            UIDocumentPickerViewController::alloc(mtm),
            &types,
            as_copy,
        );
        picker.setAllowsMultipleSelection(request.multiple);
        present(
            presenter,
            &picker,
            Box::new(move |urls| {
                let paths = urls.map(|urls| file_paths(&urls, !as_copy));
                done_tx.send(Ok(paths)).ok();
            }),
        )
    }

    pub(crate) fn present_save(
        presenter: &UIViewController,
        directory: &std::path::Path,
        suggested_name: Option<&str>,
        done_tx: oneshot::Sender<Result<Option<PathBuf>>>,
    ) -> Option<Retained<DocumentPickerDelegate>> {
        let source = super::export_source(&std::env::temp_dir(), suggested_name);
        let made = source
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&source, []));
        let Some(source_url) = made.ok().and_then(|()| NSURL::from_file_path(&source)) else {
            done_tx
                .send(Err(anyhow!("could not create {} to export", source.display())))
                .ok();
            return None;
        };
        let picker = UIDocumentPickerViewController::initForExportingURLs_asCopy(
            UIDocumentPickerViewController::alloc(presenter.mtm()),
            &NSArray::from_retained_slice(&[source_url]),
            true,
        );
        picker.setDirectoryURL(NSURL::from_directory_path(directory).as_deref());
        Some(present(
            presenter,
            &picker,
            Box::new(move |urls| {
                std::fs::remove_file(&source).ok();
                let path = urls.and_then(|urls| file_paths(&urls, true).into_iter().next());
                done_tx.send(Ok(path)).ok();
            }),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(files: bool, directories: bool, multiple: bool) -> PathPromptOptions {
        PathPromptOptions {
            files,
            directories,
            multiple,
            prompt: None,
        }
    }

    #[test]
    fn options_become_open_requests() {
        let images = PathFilter::new("Images").extensions(["png"]);
        let any = PathFilter::new("All files").mime(["*/*"]);
        let rows: [(&str, PathPromptOptions, Vec<PathFilter>, OpenRequest); 5] = [
            (
                "files, no filters: any item",
                options(true, false, false),
                vec![],
                OpenRequest { kind: OpenKind::Files(vec![any.clone()]), multiple: false },
            ),
            (
                "files with filters, multiple",
                options(true, false, true),
                vec![images.clone()],
                OpenRequest { kind: OpenKind::Files(vec![images.clone()]), multiple: true },
            ),
            (
                "directories only: folders",
                options(false, true, false),
                vec![images.clone()],
                OpenRequest { kind: OpenKind::Folders, multiple: false },
            ),
            (
                "files and directories: files win",
                options(true, true, false),
                vec![],
                OpenRequest { kind: OpenKind::Files(vec![any.clone()]), multiple: false },
            ),
            (
                "neither: files (iOS has no empty picker)",
                options(false, false, false),
                vec![],
                OpenRequest { kind: OpenKind::Files(vec![any]), multiple: false },
            ),
        ];
        for (name, options, filters, request) in rows {
            assert_eq!(open_request(&options, &filters), request, "{name}");
        }
    }

    #[test]
    fn suggested_names_become_export_sources() {
        let tmp = Path::new("/tmp");
        let rows: [(&str, Option<&str>, &str); 4] = [
            ("suggested name", Some("notes.txt"), "/tmp/parallax-save/notes.txt"),
            ("none: Tauri's \"file\"", None, "/tmp/parallax-save/file"),
            ("a path keeps its last component", Some("a/b/photo.png"), "/tmp/parallax-save/photo.png"),
            ("empty: \"file\"", Some(""), "/tmp/parallax-save/file"),
        ];
        for (name, suggested, source) in rows {
            assert_eq!(export_source(tmp, suggested), Path::new(source), "{name}");
        }
    }
}
