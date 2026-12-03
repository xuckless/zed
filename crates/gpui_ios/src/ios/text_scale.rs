//! Dynamic Type: the user's preferred text size (Settings > Accessibility > Display & Text Size > Larger Text) as
//! GPUI's text scale factor (`Platform::text_scale_factor`, upstream's hook, filled only on Linux upstream).

// Ported from flutter/flutter engine/src/flutter/shell/platform/darwin/ios/framework/Source/FlutterViewController.mm
// @ 3.50.1 (ae9b586f34a8443573f82ef57c3bf914a908cbf7), `-textScaleFactor`. Copyright 2014 The Flutter Authors.
// BSD-3-Clause, see third_party/flutter/LICENSE.
// Dropped: the app-extension branch (no shared application: Flutter logs and returns 1.0; GPUI apps are not
// extensions), and the settings channel `onUserSettingsChanged:` sends it on (GPUI's callback instead).

use objc2::MainThreadMarker;
use objc2_ui_kit::{
    UIApplication, UIContentSizeCategory, UIContentSizeCategoryAccessibilityExtraExtraExtraLarge,
    UIContentSizeCategoryAccessibilityExtraExtraLarge, UIContentSizeCategoryAccessibilityExtraLarge,
    UIContentSizeCategoryAccessibilityLarge, UIContentSizeCategoryAccessibilityMedium,
    UIContentSizeCategoryExtraExtraExtraLarge, UIContentSizeCategoryExtraExtraLarge,
    UIContentSizeCategoryExtraLarge, UIContentSizeCategoryExtraSmall, UIContentSizeCategoryLarge,
    UIContentSizeCategoryMedium, UIContentSizeCategorySmall,
};

/// Each content size category's "body" text size in points. The delta is computed by approximating Apple's
/// typography guidelines: https://developer.apple.com/ios/human-interface-guidelines/visual-design/typography/
/// A new category gets a row here; one missing from it scales by 1.0, as in Flutter.
fn body_sizes() -> [(&'static UIContentSizeCategory, f32); 12] {
    // SAFETY: UIKit's content size category names, immutable statics.
    unsafe {
        [
            // Non-accessibility sizes for "body" text are:
            (UIContentSizeCategoryExtraSmall, 14.),
            (UIContentSizeCategorySmall, 15.),
            (UIContentSizeCategoryMedium, 16.),
            (UIContentSizeCategoryLarge, LARGE_BODY_SIZE),
            (UIContentSizeCategoryExtraLarge, 19.),
            (UIContentSizeCategoryExtraExtraLarge, 21.),
            (UIContentSizeCategoryExtraExtraExtraLarge, 23.),
            // Accessibility sizes for "body" text are:
            (UIContentSizeCategoryAccessibilityMedium, 28.),
            (UIContentSizeCategoryAccessibilityLarge, 33.),
            (UIContentSizeCategoryAccessibilityExtraLarge, 40.),
            (UIContentSizeCategoryAccessibilityExtraExtraLarge, 47.),
            (UIContentSizeCategoryAccessibilityExtraExtraExtraLarge, 53.),
        ]
    }
}

/// We compute the scale as relative difference from size L (large, the default size), where
/// L is assumed to have scale 1.0.
const LARGE_BODY_SIZE: f32 = 17.;

/// The scale for `category`: its body size over Large's.
fn scale_for(category: &UIContentSizeCategory) -> f32 {
    body_sizes()
        .into_iter()
        .find(|(known, _)| *known == category)
        .map_or(1., |(_, size)| size / LARGE_BODY_SIZE)
}

/// The text scale factor for the app's current content size category.
pub(super) fn text_scale_factor(main_thread: MainThreadMarker) -> f32 {
    scale_for(&UIApplication::sharedApplication(main_thread).preferredContentSizeCategory())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Flutter's table, row by row: (name, category, scale). FlutterViewControllerTest.mm has no rows for it.
    #[test]
    fn every_category_scales_from_large() {
        // SAFETY: UIKit's content size category names, immutable statics.
        let rows: [(&str, &UIContentSizeCategory, f32); 13] = unsafe {
            [
                ("extra_small", UIContentSizeCategoryExtraSmall, 14. / 17.),
                ("small", UIContentSizeCategorySmall, 15. / 17.),
                ("medium", UIContentSizeCategoryMedium, 16. / 17.),
                ("large_is_one", UIContentSizeCategoryLarge, 1.),
                ("extra_large", UIContentSizeCategoryExtraLarge, 19. / 17.),
                ("extra_extra_large", UIContentSizeCategoryExtraExtraLarge, 21. / 17.),
                ("extra_extra_extra_large", UIContentSizeCategoryExtraExtraExtraLarge, 23. / 17.),
                ("accessibility_medium", UIContentSizeCategoryAccessibilityMedium, 28. / 17.),
                ("accessibility_large", UIContentSizeCategoryAccessibilityLarge, 33. / 17.),
                ("accessibility_extra_large", UIContentSizeCategoryAccessibilityExtraLarge, 40. / 17.),
                ("accessibility_xxl", UIContentSizeCategoryAccessibilityExtraExtraLarge, 47. / 17.),
                ("accessibility_xxxl", UIContentSizeCategoryAccessibilityExtraExtraExtraLarge, 53. / 17.),
                ("unspecified_is_one", objc2_ui_kit::UIContentSizeCategoryUnspecified, 1.),
            ]
        };
        for (name, category, scale) in rows {
            assert_eq!(scale_for(category), scale, "{name}");
        }
    }
}
