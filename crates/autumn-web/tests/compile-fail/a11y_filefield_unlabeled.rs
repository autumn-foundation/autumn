//! Issue #1706: an unlabeled `FileField` cannot be rendered. WCAG 1.3.1 /
//! 3.3.2 / 4.1.2 — only `FileField<Labeled>` implements `ToHtml`, so calling
//! `.to_html()` on a `FileField<NoLabel>` (no `.label(..)`/`.aria_label(..)`/
//! `.labelled_by(..)`) is a compile error.

use autumn_web::a11y::FileField;
use maud::ToHtml;

fn main() {
    let _markup = FileField::new("avatar").accept("image/*").to_html();
}
