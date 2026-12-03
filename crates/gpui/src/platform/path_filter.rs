use crate::SharedString;

/// A file-type filter for [`App::prompt_for_paths_filtered`](crate::App::prompt_for_paths_filtered) and
/// [`App::prompt_for_new_path_filtered`](crate::App::prompt_for_new_path_filtered): one named group of file
/// extensions and MIME types, as every OS file dialog takes them (NSOpenPanel's content types, IFileDialog's
/// file types, the XDG portal's filters, UIDocumentPicker's types, Android's SAF MIME types, `<input accept>`).
///
/// macOS, iOS and the web show the files any filter matches; Windows and Linux show the filters as a file-type
/// dropdown, [`PathFilter::with_all_supported`] first. A platform that cannot filter shows every file. Build one with
/// [`PathFilter::new`] and the `extensions` / `mime` builders, so a field added later is not a breaking change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PathFilter {
    /// The group's name, as the dialog shows it ("Images").
    pub name: SharedString,
    /// File extensions without the dot ("png"), matched case-insensitively by the OS.
    pub extensions: Vec<SharedString>,
    /// MIME types ("image/png", "image/*"), for the platforms that filter by type.
    pub mime: Vec<SharedString>,
}

impl PathFilter {
    /// A filter named `name` that matches nothing until extensions or MIME types are added.
    pub fn new(name: impl Into<SharedString>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    /// Adds file extensions; a leading dot is dropped (".png" and "png" are the same).
    pub fn extensions(mut self, extensions: impl IntoIterator<Item = impl Into<SharedString>>) -> Self {
        self.extensions.extend(extensions.into_iter().map(|extension| {
            let extension: SharedString = extension.into();
            match extension.strip_prefix('.') {
                Some(bare) => SharedString::from(bare.to_string()),
                None => extension,
            }
        }));
        self
    }

    /// Adds MIME types.
    pub fn mime(mut self, mime: impl IntoIterator<Item = impl Into<SharedString>>) -> Self {
        self.mime.extend(mime.into_iter().map(Into::into));
        self
    }

    /// The extensions as glob patterns ("*.png"), the form Windows' file types and the XDG portal take.
    pub fn globs(&self) -> Vec<String> {
        self.extensions
            .iter()
            .map(|extension| format!("*.{extension}"))
            .collect()
    }

    /// The filters as a file-type dropdown takes them (Windows' IFileDialog, the XDG portal): with more than one, a
    /// combined filter of every extension and MIME type comes first. A dropdown applies one filter at a time, the
    /// first on opening, so without it "Images" and "Videos" would open on images only, where macOS and the web
    /// show the union of all filters.
    pub fn with_all_supported(filters: &[PathFilter]) -> Vec<PathFilter> {
        if filters.len() < 2 {
            return filters.to_vec();
        }
        let union = |field: fn(&PathFilter) -> &Vec<SharedString>| {
            let mut all: Vec<SharedString> = Vec::new();
            for value in filters.iter().flat_map(field) {
                if !all.contains(value) {
                    all.push(value.clone());
                }
            }
            all
        };
        let all = PathFilter {
            name: ALL_SUPPORTED.into(),
            extensions: union(|filter| &filter.extensions),
            mime: union(|filter| &filter.mime),
        };
        std::iter::once(all).chain(filters.iter().cloned()).collect()
    }
}

/// The name of the combined filter [`PathFilter::with_all_supported`] puts first.
const ALL_SUPPORTED: &str = "All supported files";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_filter_builds_and_globs() {
        // (name, filter, extensions, mime, globs)
        let rows: [(&str, PathFilter, &[&str], &[&str], &[&str]); 4] = [
            ("empty", PathFilter::new("Any"), &[], &[], &[]),
            (
                "extensions",
                PathFilter::new("Images").extensions(["png", "jpg"]),
                &["png", "jpg"],
                &[],
                &["*.png", "*.jpg"],
            ),
            (
                "leading dot dropped",
                PathFilter::new("Text").extensions([".txt", "md"]),
                &["txt", "md"],
                &[],
                &["*.txt", "*.md"],
            ),
            (
                "mime only has no globs",
                PathFilter::new("Images").mime(["image/*"]),
                &[],
                &["image/*"],
                &[],
            ),
        ];
        for (name, filter, extensions, mime, globs) in rows {
            assert_eq!(filter.extensions, extensions, "{name}: extensions");
            assert_eq!(filter.mime, mime, "{name}: mime");
            assert_eq!(filter.globs(), globs, "{name}: globs");
        }
    }

    #[test]
    fn dropdowns_get_all_supported_first() {
        let images = PathFilter::new("Images").extensions(["png", "jpg"]).mime(["image/*"]);
        let videos = PathFilter::new("Videos").extensions(["mp4", "png"]).mime(["video/*"]);
        let all = PathFilter::new(ALL_SUPPORTED)
            .extensions(["png", "jpg", "mp4"])
            .mime(["image/*", "video/*"]);
        let rows: [(&str, Vec<PathFilter>, Vec<PathFilter>); 3] = [
            ("no filters: none", vec![], vec![]),
            ("one filter: as given", vec![images.clone()], vec![images.clone()]),
            (
                "two filters: their union first, no repeats (images and videos open together)",
                vec![images.clone(), videos.clone()],
                vec![all, images, videos],
            ),
        ];
        for (name, filters, dropdown) in rows {
            assert_eq!(PathFilter::with_all_supported(&filters), dropdown, "{name}");
        }
    }
}
