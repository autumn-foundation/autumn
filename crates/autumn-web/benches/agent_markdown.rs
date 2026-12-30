//! Benchmark: an AI agent that reads an app's pages as Markdown
//! (`Accept: text/markdown`, on by default, see `docs/guide/aeo.md`).
//!
//! # Workload
//!
//! A small site through the full router: a guide page (headings, prose with
//! links and inline code, code blocks, nested lists, a settings table), a
//! catalogue page of 48 products (nested Tailwind `div`s, images, links), and
//! a blog post (long paragraphs, a quote, a comment list). Each page has the
//! head, navigation, icons, inline scripts and footer a real layout has. The
//! handlers answer with a page that is already rendered, so the cost is the
//! negotiation and the conversion, not the template.
//!
//! Each request asks for one of the pages in turn. The answer must be
//! Markdown, and must be the same as the page's first answer; anything else
//! panics.
//!
//! ```sh
//! scripts/bolt-profile.sh autumn-web/agent_markdown
//! ```
//!
//! `--requests N` sends N requests after a warm-up of one request per page.
//! `--print` writes the three Markdown answers to stdout and stops: compare
//! the output of two builds to see that a change keeps every byte.

use std::fmt::Write as _;
use std::hint::black_box;
use std::sync::LazyLock;

use autumn_web::prelude::*;
use autumn_web::reexports::axum::response::Html;
use autumn_web::test::{TestApp, TestClient};

const PATHS: [&str; 3] = ["/guide", "/products", "/blog/roasting"];

fn page(title: &str, description: &str, body: &str) -> String {
    let icons: String = (0..6)
        .map(|n| {
            format!(
                r#"<a href="/section-{n}" class="flex items-center gap-2 rounded px-3 py-2 text-sm font-medium text-stone-700 hover:bg-stone-100"><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" class="h-5 w-5"><path stroke-linecap="round" d="M2.25 12l8.954-8.955c.44-.439 1.152-.439 1.591 0L21.75 12M4.5 9.75v10.125c0 .621.504 1.125 1.125 1.125H9.75"/></svg><span>Section {n}</span></a>"#
            )
        })
        .collect();
    format!(
        r#"<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>{title} · Café Müller</title><meta name="description" content="{description}"><link rel="stylesheet" href="/static/css/autumn.css"><link rel="icon" href="/static/favicon.svg"><script src="/static/js/htmx.min.js" defer></script><script>(function () {{ var t = localStorage.getItem("theme"); if (t === "dark" || (!t && window.matchMedia("(prefers-color-scheme: dark)").matches)) {{ document.documentElement.classList.add("dark"); }} }})();</script><script type="application/ld+json">{{"@context":"https://schema.org","@type":"WebPage","name":"{title}","description":"{description}","publisher":{{"@type":"Organization","name":"Café Müller","url":"https://shop.example.com"}}}}</script></head><body class="bg-stone-50 text-stone-900 antialiased"><header class="border-b bg-white"><nav class="mx-auto flex max-w-5xl gap-4 p-4" aria-label="Main">{icons}</nav></header><main id="content" class="mx-auto max-w-5xl p-6">{body}</main><footer class="border-t p-6 text-sm text-stone-500"><p>© Café Müller. Prices include VAT.</p></footer></body></html>"#
    )
}

fn guide() -> String {
    let mut body = String::from(
        r#"<article class="prose"><h1 id="jobs">Background jobs</h1><p>Move slow work out of the request. This guide shows how to declare a job, enqueue it and watch it run.</p>"#,
    );
    for n in 1..=10 {
        let _ = write!(
            body,
            r##"<h2 id="step-{n}"><a class="anchor" href="#step-{n}">Step {n}: queue settings</a></h2>
<p>Set <code>jobs.workers</code> to the number of jobs that may run at the same time. The default is <strong>one per core</strong>, which fits work that uses the CPU; see <a href="/guide/capacity?from=jobs&amp;step={n}">the capacity guide</a> for work that waits on a <em>slow</em> service. A job that fails runs again after a delay that doubles, up to <code>max_attempts</code> times &mdash; then it moves to the dead letter list.</p>
<pre><code class="language-rust">#[job(queue = "mail", max_attempts = {n})]
async fn send_welcome(user: UserId, db: Db) -&gt; AutumnResult&lt;()&gt; {{
    let user = User::find(user, &amp;db).await?;
    // The address can be missing while the import runs.
    Mailer::send(&amp;user.email, "Welcome").await?;
    Ok(())
}}
</code></pre>
<ul>
<li>A queue has its own limit, so mail never waits for reports.</li>
<li>A job can carry a key:
<ul><li>the same key does not run twice at the same time;</li><li>a finished key is free again.</li></ul>
</li>
<li>Read <a href="/guide/webhooks">the webhook guide</a> when another system must hear about it.</li>
</ul>
"##
        );
    }
    body.push_str(r#"<h2>Settings</h2><table class="w-full"><thead><tr><th>Key</th><th>Default</th><th>What it does</th></tr></thead><tbody>"#);
    for n in 0..16 {
        let _ = write!(
            body,
            "<tr><td><code>jobs.setting_{n}</code></td><td><code>{}</code></td><td>Seconds a worker waits before step {n} of its shutdown.</td></tr>",
            n * 5
        );
    }
    body.push_str("</tbody></table></article>");
    page("Background jobs", "How to run slow work later.", &body)
}

fn products() -> String {
    let mut body = String::from(
        r#"<h1 class="text-2xl font-bold">Fresh this week</h1><div class="mt-6 grid grid-cols-3 gap-4">"#,
    );
    for id in 0..48 {
        let pounds = 5 + id % 17;
        let _ = write!(
            body,
            r#"<article id="product-{id}" class="rounded border bg-white p-4 shadow-sm"><div class="aspect-square overflow-hidden rounded"><img src="/static/products/{id}.webp" alt="Bag of roast {id}" width="320" height="240" loading="lazy"></div><div class="mt-2"><h2 class="text-lg font-semibold"><a href="/products/{id}">House roast № {id}</a></h2><p class="text-sm text-stone-600">Washed &amp; sun-dried beans with notes of cherry, cacao and &quot;burnt&quot; sugar.</p><div class="mt-2 flex justify-between"><span class="font-mono">£{pounds}.50</span><form hx-post="/cart" hx-swap="none"><input type="hidden" name="id" value="{id}"><button type="submit" class="rounded bg-stone-900 px-3 py-1 text-white">Add to cart</button></form></div></div></article>"#
        );
    }
    body.push_str("</div>");
    page(
        "Fresh this week",
        "Coffee we roasted in the last seven days.",
        &body,
    )
}

fn post() -> String {
    let mut body = String::from(
        r#"<article><header><h1>What a roaster hears</h1><p class="text-sm">By <a href="/authors/ines" rel="author">Inês Duarte</a>, <time datetime="2026-10-04">4 October 2026</time></p></header>"#,
    );
    for n in 1..=14 {
        let _ = write!(
            body,
            r#"<p class="mt-4 leading-relaxed">The first crack comes near 196 °C, and it is a sound before it is a number: dry, quick, like twigs on a fire. In batch {n} we let the drum run for another <strong>ninety seconds</strong>, long enough for the sugars to turn and short enough to keep the fruit. "You stop when it is <em>almost</em> right," my teacher said, "because the beans go on without you." We wrote down what we heard, what we smelled and what the probe said, and the three did not agree (<a href="https://notes.example.org/roast/{n}">the full log is here</a>).</p>"#
        );
        if n % 5 == 0 {
            body.push_str(r#"<blockquote class="border-l-4 pl-4"><p>A good cup is a small argument between sugar and acid.</p><p>— from the shop's first notebook</p></blockquote>"#);
        }
    }
    body.push_str(r#"<section id="comments"><h2>Comments</h2><ol class="space-y-4">"#);
    for n in 1..=12 {
        let _ = write!(
            body,
            r#"<li id="comment-{n}"><div class="flex gap-2"><img src="/avatars/{n}.webp" alt=""><strong>reader_{n}</strong></div><p>I tried this at home in a pan &amp; it worked on the third go. Batch {n} was too dark.</p></li>"#
        );
    }
    body.push_str("</ol></section></article>");
    page(
        "What a roaster hears",
        "Notes on the sound of first crack.",
        &body,
    )
}

static GUIDE: LazyLock<String> = LazyLock::new(guide);
static PRODUCTS: LazyLock<String> = LazyLock::new(products);
static POST: LazyLock<String> = LazyLock::new(post);

#[get("/guide")]
async fn guide_page() -> Html<&'static str> {
    Html(GUIDE.as_str())
}

#[get("/products")]
async fn products_page() -> Html<&'static str> {
    Html(PRODUCTS.as_str())
}

#[get("/blog/roasting")]
async fn post_page() -> Html<&'static str> {
    Html(POST.as_str())
}

async fn read(client: &TestClient, path: &str) -> Vec<u8> {
    let response = client
        .get(path)
        .header("accept", "text/markdown, text/html;q=0.8, */*;q=0.1")
        .header("user-agent", "Claude-User/1.0")
        .send()
        .await;
    response.assert_ok();
    let kind = response.header("content-type").unwrap_or_default();
    assert!(kind.starts_with("text/markdown"), "{path}: {kind}");
    response.body
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let requests = args
        .iter()
        .position(|arg| arg == "--requests")
        .and_then(|at| args.get(at + 1))
        .map_or(300, |n| n.parse().expect("--requests needs a number"));

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(async {
            let client = TestApp::new()
                .routes(routes![guide_page, products_page, post_page])
                .build();
            // The first answers hold every one-time cost, so `--requests 0`
            // is the baseline of the rest.
            let mut expected = Vec::new();
            for path in PATHS {
                expected.push(read(&client, path).await);
            }
            if args.iter().any(|arg| arg == "--print") {
                for markdown in &expected {
                    println!("{}", String::from_utf8_lossy(markdown));
                }
                return;
            }
            for (path, want) in PATHS.iter().zip(&expected).cycle().take(requests) {
                let got = read(&client, path).await;
                assert!(got == *want, "{path}: a different answer");
                black_box(got);
            }
        });
}
