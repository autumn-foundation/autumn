# Widget stories

Autumn ships a Storybook-equivalent for its built-in maud widgets: a browsable
gallery at `/_stories` where every widget renders live above the exact source
snippet that produced it, plus a CI harness that fails the framework build when
a widget loses its example or stops rendering. Apps can serve the built-in
gallery as-is, extend it with their own widgets, or run an app-only gallery.

The index page lists stories in a grouped sidebar; each detail page at
`/_stories/{slug}` shows the live render, a **Source** tab with a copyable
snippet, and a **Rendered HTML** tab with the escaped output — styled by the
same framework widget stylesheet (`autumn-widgets.css`) your app already
serves.

## Enabling the gallery

Two switches are required — registering the gallery on the builder, and
enabling the routes in config:

```rust
use autumn_web::prelude::*;

#[autumn_web::main]
async fn main() {
    autumn_web::app()
        .with_story_gallery(StoryGallery::builtin())
        .routes(routes![/* ... */])
        .run()
        .await;
}
```

```toml
[stories]
enabled = true
```

Without the config flag the routes are absent (`/_stories` → 404) even when a
gallery is registered; without the registration the routes serve an empty-state
page pointing at `with_story_gallery`. The environment override is
`AUTUMN_STORIES__ENABLED=true`.

`/_stories` is a reserved framework path while the gallery is enabled, like
`/_autumn/mail` for the mail preview.

## Dev-only vs public showcase (profiles)

Unlike the dev-only mail preview, stories may be enabled in **any** profile —
serving the gallery publicly is a supported use, and it is safe because stories
only ever render synthetic demo data defined inside their own blocks. Profile
gating uses the standard config layering:

```toml
# Private app: gallery under `autumn dev`, 404 in prod.
[stories]
enabled = false

[profile.dev.stories]
enabled = true
```

```toml
# Public showcase: gallery served in production.
[stories]
enabled = false

[profile.prod.stories]
enabled = true
```

Wherever the resolved flag is false, the routes are not mounted at all — the
gallery is absent, not merely hidden.

## Authoring stories with `story!`

A story is a group, a name, and a brace-delimited block:

```rust
use autumn_web::prelude::*;

let badge = story! {
    "App",
    "Team badge",
    {
        maud::html! { span class="team-badge" { "Platform" } }
    }
};
```

The block is **both** executed for the live render **and** captured
byte-for-byte — comments and formatting included — as the displayed snippet,
so the code shown in the Source tab is provably the code that rendered.
That imposes two rules:

- **Blocks are self-contained.** Define demo data inside the block (a local
  struct, a `vec!` of sample rows) so the snippet is a complete, copyable
  example.
- **Blocks are zero-arg pure functions.** The block is coerced to a plain
  `fn() -> Markup` pointer, so capturing anything from the surrounding
  environment — a `Db` handle, `AppState`, request data, any local — is a
  compile error. No extractors, no async, no I/O.

The URL slug derives from the name (`"Team badge"` → `team-badge`):
lowercase, alphanumeric runs joined by `-`. Two stories whose names produce
the same slug panic at startup with a message naming both — rename one. A
name with no alphanumeric characters panics at construction.

A story that panics while rendering does not take the gallery down: the index
never executes render functions, and the detail page returns a 500 error page
naming the story. Note that the caught panic still runs the process panic hook,
so each view of a broken story's detail page emits a panic report to the logs —
worth keeping in mind when exposing a gallery with custom stories publicly.

## Registering custom app widgets

Extend the built-in set, or start empty with the builtin-free constructor:

```rust
use autumn_web::prelude::*;

fn app_stories() -> Vec<Story> {
    vec![
        story! {
            "App",
            "Team badge",
            {
                maud::html! { span class="team-badge" { "Platform" } }
            }
        },
    ]
}

// Built-ins plus your own — your stories appear under their group ("App")
// in the same sidebar:
autumn_web::app().with_story_gallery(StoryGallery::builtin().extend(app_stories()));

// Or an app-only gallery with no framework stories:
autumn_web::app().with_story_gallery(StoryGallery::new().extend(app_stories()));
```

## Stories from a UI crate

A UI crate (see [UI preview](ui-preview.md)) has a `Catalogue` of fixtures.
Add it to the gallery, and each fixture is a story:

```rust
autumn_web::app().with_story_gallery(
    StoryGallery::builtin().catalogue(shop_ui::catalogue()),
);
```

- A fixture story takes the fixture's group and title. Its slug is the
  fixture id with a `ui-` prefix (`/_stories/ui-greeting`), so it does not
  collide with a built-in story.
- A fragment renders in the gallery page. Each gallery page links the
  stylesheets of the catalogue's shell, so the fragment has the app's styles.
- `/_stories/{slug}/page` shows the fixture as a whole page in the
  catalogue's shell. A page fixture is a whole document, so the gallery
  links to it there and does not render it inline.
- Asset URLs go through `autumn_web::assets::Fingerprinted`, the
  `autumn_ui::AssetUrls` that gives the URL `asset_url` gives. Framework
  scripts and plugin bundles always get a content-hashed URL. App files get
  one in a release build or with embedded assets. In other debug builds they
  keep their bare `/static` path.
- The catalogue's mock routes are not mounted. An htmx request from a
  fixture goes to the app's own route. Use `autumn dev --ui` to preview with
  the mocks.

## Stories from plugins

`with_story_gallery` adds to the gallery (#3400). Each call adds its
stories. Thus a plugin can add its own stories. Start a plugin gallery from
`StoryGallery::new()`, not `StoryGallery::builtin()`. If two stories have
the same slug, the app panics at startup.

A plugin story can have its own CSS and JS. Add the URLs to the gallery.
Each gallery page links them after the core assets:

```rust
StoryGallery::new()
    .extend(pack_stories())
    .stylesheet("/static/_plugins/swatch/swatch.css")
    .script("/static/_plugins/swatch/swatch.js")
```

`AppBuilder::widget_pack` does all of this for a widget pack. See
[Widget Packs](widget-packs.md).

`StoryGallery::routes()` returns the underlying sub-router if you need to
mount it manually; note the handlers read the registry from the `AppState`
extension, so `with_story_gallery` (which installs it) is the normal path.

## What CI checks

For framework contributors, `crates/autumn-web/tests/integration/stories.rs` is the
anti-rot harness. On every `cargo test` it renders each built-in story and
asserts no panic, non-empty output, balanced/well-formed HTML, unique
well-formed slugs, and non-empty groups and names. A two-layer coverage gate
then enforces that widgets cannot ship without examples:

1. an `EXPECTED_STORY_SLUGS` inventory is diffed both ways against
   `stories::builtin()`, and
2. every public render fn in `src/widgets/`, `src/ui/pagination.rs`,
   `src/flash.rs` and `src/wizard.rs`, and every `src/a11y.rs` primitive, must
   appear in at least one builtin story's source.

Adding a widget without a story fails CI with instructions: add a `story!`
block in `crates/autumn-web/src/stories/builtin.rs` and, for a new top-level widget, add
its slug to the inventory.

The `widgets-browser.yml` job also loads each story page in Chromium
(issue #3398). The job fails when axe-core finds a serious or critical
violation, in the light scheme or in the dark scheme. Each interactive story
has a keyboard test. See CONTRIBUTING.md "Widget browser gate".

## Reference

Routes (mounted iff `stories.enabled` resolves true; listed by
`autumn routes` under the same condition):

| Method | Path | Purpose |
|--------|------|---------|
| GET | `/_stories` | Grouped story index |
| GET | `/_stories/{slug}` | Live render + Source + Rendered HTML tabs |
| GET | `/_stories/{slug}/page` | A fixture story as a whole page, in its catalogue's shell |

Configuration:

| Key | Default | Purpose |
|-----|---------|---------|
| `stories.enabled` | `false` | Mount the gallery routes (any profile; `AUTUMN_STORIES__ENABLED` overrides) |

Related: the dev mail preview (`/_autumn/mail`, see the [mail guide](mail.md)) follows
the same registry-plus-config pattern but is hardwired dev-only; the story
gallery is profile-agnostic by design.
