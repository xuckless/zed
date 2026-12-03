//! Ported from expo/expo packages/expo-document-picker/ios/DocumentPickerModule.swift (`toUTType`) @ 2868d361d10c
//! (expo-document-picker@58.0.5). Copyright (c) 2015-present 650 Industries, Inc. (aka Expo). MIT, see LICENSE-EXPO.
//!
//! `gpui::PathFilter`s as the UTTypes Apple's file dialogs take: NSOpenPanel / NSSavePanel's `allowedContentTypes`
//! (gpui_macos) and UIDocumentPickerViewController's content types (gpui_ios). `type_queries` is pure, so
//! scripts/patch-test.sh runs its tests on the host (`apple-pure`); `content_types` asks UniformTypeIdentifiers.

use gpui::{PathFilter, SharedString};

/// How one UTType is looked up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeQuery {
    /// `UTType(identifier)`: the wildcard MIME types, which `UTType(mimeType:)` doesn't know.
    Identifier(&'static str),
    /// `UTType(filenameExtension:)`.
    Extension(SharedString),
    /// `UTType(mimeType:)`.
    Mime(SharedString),
}

/// Expo's `toUTType` switch: wildcard MIME type → the UTType it means (`UTType.item`, `.image`, `.movie`, `.audio`,
/// `.text`). Add a row for another wildcard; any other MIME type goes to `UTType(mimeType:)`.
const MIME_WILDCARDS: [(&str, &str); 5] = [
    ("*/*", ANY_ITEM),
    ("image/*", "public.image"),
    ("video/*", "public.movie"),
    ("audio/*", "public.audio"),
    ("text/*", "public.text"),
];

/// `UTType.item`: every file and folder.
const ANY_ITEM: &str = "public.item";

/// Every filter's extensions, then its MIME types, in order. A type UniformTypeIdentifiers doesn't know is dropped by
/// `content_types`, as Expo's `compactMap` drops it.
pub fn type_queries(filters: &[PathFilter]) -> Vec<TypeQuery> {
    filters
        .iter()
        .flat_map(|filter| {
            let extensions = filter.extensions.iter().cloned().map(TypeQuery::Extension);
            let mime = filter.mime.iter().map(|mime| {
                match MIME_WILDCARDS.iter().find(|(wildcard, _)| *wildcard == mime.as_ref()) {
                    Some((_, identifier)) => TypeQuery::Identifier(identifier),
                    None => TypeQuery::Mime(mime.clone()),
                }
            });
            extensions.chain(mime)
        })
        .collect()
}

/// The UTTypes the filters name, for `allowedContentTypes` / `forOpeningContentTypes:`. When none of them is a type
/// UniformTypeIdentifiers knows, any item (`public.item`): an empty list greys out every file in iOS's picker.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub fn content_types(
    filters: &[PathFilter],
) -> objc2::rc::Retained<objc2_foundation::NSArray<objc2_uniform_type_identifiers::UTType>> {
    use objc2_foundation::{NSArray, NSString};
    use objc2_uniform_type_identifiers::UTType;
    let mut types: Vec<_> = type_queries(filters)
        .into_iter()
        .filter_map(|query| match query {
            TypeQuery::Identifier(identifier) => {
                UTType::typeWithIdentifier(&NSString::from_str(identifier))
            }
            TypeQuery::Extension(extension) => {
                UTType::typeWithFilenameExtension(&NSString::from_str(&extension))
            }
            TypeQuery::Mime(mime) => UTType::typeWithMIMEType(&NSString::from_str(&mime)),
        })
        .collect();
    if types.is_empty() {
        types.extend(UTType::typeWithIdentifier(&NSString::from_str(ANY_ITEM)));
    }
    NSArray::from_retained_slice(&types)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_become_type_queries() {
        let ext = |e: &'static str| TypeQuery::Extension(e.into());
        let mime = |m: &'static str| TypeQuery::Mime(m.into());
        let rows: [(&str, Vec<PathFilter>, Vec<TypeQuery>); 5] = [
            ("no filters", vec![], vec![]),
            (
                "extensions in order",
                vec![PathFilter::new("Images").extensions(["png", "jpg"])],
                vec![ext("png"), ext("jpg")],
            ),
            (
                "plain MIME type",
                vec![PathFilter::new("PDF").mime(["application/pdf"])],
                vec![mime("application/pdf")],
            ),
            (
                "every wildcard of toUTType",
                vec![PathFilter::new("All").mime(["*/*", "image/*", "video/*", "audio/*", "text/*"])],
                vec![
                    TypeQuery::Identifier("public.item"),
                    TypeQuery::Identifier("public.image"),
                    TypeQuery::Identifier("public.movie"),
                    TypeQuery::Identifier("public.audio"),
                    TypeQuery::Identifier("public.text"),
                ],
            ),
            (
                "filters in order, extensions before MIME types",
                vec![
                    PathFilter::new("Text").mime(["text/plain"]).extensions(["txt"]),
                    PathFilter::new("Images").mime(["image/*"]),
                ],
                vec![
                    ext("txt"),
                    mime("text/plain"),
                    TypeQuery::Identifier("public.image"),
                ],
            ),
        ];
        for (name, filters, queries) in rows {
            assert_eq!(type_queries(&filters), queries, "{name}");
        }
    }
}
