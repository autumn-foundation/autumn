//! A self-contained error page.
//!
//! The page loads no asset: its CSS is inline. Use it where the app's
//! stylesheet may not be there, for example when the origin does not answer.

use maud::{DOCTYPE, Html, html};

use crate::tokens::TOKENS_CSS;

/// The CSS of the error page: the design tokens and a small layout.
///
/// The tokens carry the dark scheme.
pub const ERROR_PAGE_CSS: &str = crate::concat_const!(
    TOKENS_CSS,
    "
body {
    font-family: var(--font-family);
    margin: 0;
    min-height: 100vh;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 1rem;
    background: var(--bg);
    color: var(--text);
}
.text-center { text-align: center; }
code {
    padding: 0.125rem 0.5rem;
    border-radius: 0.25rem;
    font-size: 0.875rem;
    font-family: ui-monospace, monospace;
}
a {
    display: inline-block;
    padding: 0.5rem 1rem;
    font-size: 0.875rem;
    border-radius: 0.375rem;
    text-decoration: none;
    transition: opacity 0.15s;
}
a:hover { opacity: 0.8; }
"
);

/// Render a full error page for `status`, with its reason and a message.
///
/// ```
/// let page = autumn_ui::error_page::error_page(502, "Bad Gateway", "Try again.").into_string();
/// assert!(page.contains("<title>502 Bad Gateway</title>"));
/// assert!(page.contains("Try again."));
/// ```
#[must_use]
pub fn error_page(status: u16, reason: &str, message: &str) -> Html {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (status) " " (reason) }
                style { (Html::from_already_escaped_const(ERROR_PAGE_CSS)) }
            }
            body {
                main class="text-center" {
                    p { (status) }
                    h1 { (reason) }
                    p { (message) }
                    a href="/" { "Go to homepage" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_escapes_the_message_and_loads_no_asset() {
        let page = error_page(400, "Bad Request", "<script>x</script>").into_string();
        assert!(page.contains("&lt;script&gt;x&lt;/script&gt;"), "{page}");
        assert!(!page.contains("<script"), "{page}");
        assert!(!page.contains("<link"), "{page}");
        assert!(!page.contains(" src="), "{page}");
        assert!(page.contains(TOKENS_CSS));
    }

    #[test]
    fn the_page_names_the_status() {
        let page = error_page(502, "Bad Gateway", "The origin did not answer.").into_string();
        assert!(page.starts_with("<!DOCTYPE html>"));
        assert!(page.contains("<h1>Bad Gateway</h1>"));
        assert!(page.contains("<p>502</p>"));
    }
}
