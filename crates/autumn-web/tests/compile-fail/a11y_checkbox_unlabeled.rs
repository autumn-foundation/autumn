//! Issue #1706: an unlabeled `Checkbox` cannot be rendered. WCAG 1.3.1 /
//! 3.3.2 / 4.1.2 — only `Checkbox<Labeled>` implements `ToHtml`, so calling
//! `.to_html()` on a `Checkbox<NoLabel>` (no `.label(..)`/`.aria_label(..)`/
//! `.labelled_by(..)`) is a compile error.

use autumn_web::a11y::Checkbox;
use maud::ToHtml;

fn main() {
    let _markup = Checkbox::new("accept_terms").checked(true).to_html();
}
