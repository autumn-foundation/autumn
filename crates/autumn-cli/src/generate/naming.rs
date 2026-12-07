//! Name conversions used across the generators.
//!
//! Pure functions, fully unit-tested — no I/O, no allocations beyond the
//! returned `String`.

/// Convert `BlogPost` → `blog_post`.
#[must_use]
pub fn pascal_to_snake(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for (i, ch) in s.chars().enumerate() {
        if ch.is_uppercase() && i > 0 {
            out.push('_');
        }
        out.extend(ch.to_lowercase());
    }
    out
}

/// Convert `blog_post` → `BlogPost`.
#[must_use]
pub fn snake_to_pascal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut upper_next = true;
    for ch in s.chars() {
        if ch == '_' {
            upper_next = true;
        } else if upper_next {
            out.extend(ch.to_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Naive English pluraliser, intentionally limited to the cases that come up
/// in identifier-shaped words (table names, route paths, file names).
///
/// Word-level rules (irregulars, sibilant endings, consonant+`y`) live in
/// [`autumn_web::format::pluralize_word`], shared with the view-layer
/// `pluralize` template helper so generated identifiers and rendered page
/// text agree. This wraps it with `snake_case` segment-splitting: all input
/// is treated as a single ASCII identifier, pluralised on the *last* chunk
/// only — `blog_post` → `blog_posts`.
#[must_use]
pub fn pluralize(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    let (prefix, last) = s
        .rfind('_')
        .map_or(("", s), |idx| (&s[..=idx], &s[idx + 1..]));
    format!("{prefix}{}", autumn_web::format::pluralize_word(last))
}

/// Inverse of [`pluralize`] for the naming conventions this CLI emits:
/// `comments` → `comment`, `categories` → `category`, `boxes` → `box`.
///
/// Deliberately narrow. It exists so a scaffold DSL token that names a
/// *collection* (`comments:commentable`) can derive the singular the framework
/// column convention wants (`comment_count`, matching `#[model]`'s
/// `{snake(child)}_count`). It undoes exactly the rules
/// [`autumn_web::format::pluralize_word`] applies — including its irregulars —
/// and leaves anything it does not recognise alone, which is the right answer
/// for an already-singular token (`comment` → `comment`).
///
/// Like [`pluralize`], only the last `snake_case` segment is touched.
#[must_use]
pub fn singularize(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    let (prefix, last) = s
        .rfind('_')
        .map_or(("", s), |idx| (&s[..=idx], &s[idx + 1..]));
    format!("{prefix}{}", singularize_word(last))
}

/// Word-level half of [`singularize`].
fn singularize_word(word: &str) -> String {
    // The irregulars `pluralize_word` special-cases, read backwards.
    match word {
        "people" => return "person".to_owned(),
        "children" => return "child".to_owned(),
        "men" => return "man".to_owned(),
        "women" => return "woman".to_owned(),
        "mice" => return "mouse".to_owned(),
        "geese" => return "goose".to_owned(),
        _ => {}
    }
    let lower = word.to_ascii_lowercase();
    // `categories` → `category`. Checked before the `es` rule below, which
    // would otherwise leave `categori`.
    if let Some(stem) = lower.strip_suffix("ies")
        && !stem.is_empty()
    {
        return format!("{}y", &word[..stem.len()]);
    }
    // `boxes`/`classes`/`matches` → `box`/`class`/`match`. Only for the endings
    // `pluralize_word` actually appends `es` to, so `notes` still loses just
    // its `s`.
    if let Some(stem) = lower.strip_suffix("es")
        && (stem.ends_with("ss")
            || stem.ends_with('x')
            || stem.ends_with('z')
            || stem.ends_with("ch")
            || stem.ends_with("sh"))
    {
        return word[..stem.len()].to_owned();
    }
    // A trailing `ss` is a singular noun (`address`), not a plural `s`.
    if lower.ends_with('s') && !lower.ends_with("ss") {
        return word[..word.len() - 1].to_owned();
    }
    word.to_owned()
}

/// Convert a resource name from any reasonable casing into `snake_case`.
///
/// Tolerates already-snake-case input (`blog_post` → `blog_post`).
#[must_use]
pub fn snake(s: &str) -> String {
    if s.contains('_') || !s.chars().any(char::is_uppercase) {
        s.to_ascii_lowercase()
    } else {
        pascal_to_snake(s)
    }
}

/// Convert a resource name from any reasonable casing into `PascalCase`.
#[must_use]
pub fn pascal(s: &str) -> String {
    if s.contains('_') || !s.chars().any(char::is_uppercase) {
        snake_to_pascal(s)
    } else {
        s.to_owned()
    }
}

/// Humanize a `snake_case`/`kebab-case` token into a display label:
/// split on `_`/`-`, then title-case each word (`in_review` → `In Review`).
///
/// Shared by the admin generator's `--select` widget and the scaffold
/// generator's `enum{…}` field `<select>` widget, so both render the same
/// label for the same value.
#[must_use]
pub fn humanize_label(value: &str) -> String {
    value
        .split(['_', '-'])
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |c| {
                c.to_uppercase().collect::<String>() + chars.as_str()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pascal_to_snake_simple() {
        assert_eq!(pascal_to_snake("Post"), "post");
        assert_eq!(pascal_to_snake("BlogPost"), "blog_post");
        assert_eq!(pascal_to_snake("UserProfile"), "user_profile");
    }

    #[test]
    fn snake_to_pascal_simple() {
        assert_eq!(snake_to_pascal("post"), "Post");
        assert_eq!(snake_to_pascal("blog_post"), "BlogPost");
        assert_eq!(snake_to_pascal("user_profile"), "UserProfile");
    }

    #[test]
    fn pluralize_simple() {
        assert_eq!(pluralize("post"), "posts");
        assert_eq!(pluralize("user"), "users");
        assert_eq!(pluralize("comment"), "comments");
    }

    #[test]
    fn pluralize_consonant_y() {
        assert_eq!(pluralize("category"), "categories");
        assert_eq!(pluralize("country"), "countries");
    }

    #[test]
    fn pluralize_vowel_y_keeps_y() {
        assert_eq!(pluralize("day"), "days");
        assert_eq!(pluralize("key"), "keys");
    }

    #[test]
    fn pluralize_sibilant_endings() {
        assert_eq!(pluralize("box"), "boxes");
        assert_eq!(pluralize("buzz"), "buzzes");
        assert_eq!(pluralize("class"), "classes");
        assert_eq!(pluralize("watch"), "watches");
        assert_eq!(pluralize("dish"), "dishes");
    }

    #[test]
    fn pluralize_pluralises_only_last_segment() {
        assert_eq!(pluralize("blog_post"), "blog_posts");
        assert_eq!(pluralize("user_category"), "user_categories");
    }

    #[test]
    fn pluralize_empty_string() {
        assert_eq!(pluralize(""), "");
    }

    #[test]
    fn pluralize_irregulars() {
        assert_eq!(pluralize("person"), "people");
        assert_eq!(pluralize("child"), "children");
    }

    #[test]
    fn snake_idempotent_on_snake() {
        assert_eq!(snake("blog_post"), "blog_post");
    }

    #[test]
    fn snake_normalises_pascal() {
        assert_eq!(snake("BlogPost"), "blog_post");
    }

    #[test]
    fn pascal_idempotent_on_pascal() {
        assert_eq!(pascal("BlogPost"), "BlogPost");
    }

    #[test]
    fn pascal_normalises_snake() {
        assert_eq!(pascal("blog_post"), "BlogPost");
    }

    #[test]
    fn humanize_label_title_cases_snake_case() {
        assert_eq!(humanize_label("draft"), "Draft");
        assert_eq!(humanize_label("in_review"), "In Review");
        assert_eq!(humanize_label("archived-old"), "Archived Old");
    }

    /// `singularize` must undo exactly what `pluralize` does, including the
    /// irregulars, and leave an already-singular token alone.
    #[test]
    fn singularize_round_trips_pluralize() {
        for word in [
            "comment",
            "note",
            "category",
            "box",
            "class",
            "match",
            "dish",
            "person",
            "child",
            "man",
            "woman",
            "mouse",
            "goose",
            "blog_post",
            "quiz",
        ] {
            let plural = pluralize(word);
            assert_eq!(
                singularize(&plural),
                word,
                "singularize({plural:?}) should be {word:?}"
            );
            assert_eq!(
                singularize(word),
                word,
                "an already-singular {word:?} must be left alone"
            );
        }
    }

    /// A trailing `ss` is part of the singular noun, not a plural marker.
    #[test]
    fn singularize_leaves_a_double_s_alone() {
        assert_eq!(singularize("address"), "address");
        assert_eq!(singularize("addresses"), "address");
    }

    #[test]
    fn singularize_only_touches_the_last_snake_segment() {
        assert_eq!(singularize("blog_comments"), "blog_comment");
        assert_eq!(singularize("posts_categories"), "posts_category");
    }

    #[test]
    fn singularize_of_empty_is_empty() {
        assert_eq!(singularize(""), "");
    }

    // Table-name inference is written twice: `autumn_web::format::pluralize_word`
    // (used here, and by the view-layer `pluralize` helper) and
    // `autumn_macros_support::naming::pluralize_word` (used by `#[model]` and
    // `#[repository]`, which cannot depend on autumn-web). `generate model`
    // emits a bare `#[autumn_web::model]` and a `schema.rs` table named here, so
    // the two copies must agree or the generated app names a schema module that
    // does not exist (#1753). This crate depends on both, so it is where a drift
    // between them fails a test.

    /// The struct-name inference `#[model]` runs on the struct `generate model`
    /// emits for `name`.
    fn macro_inferred_table(name: &str) -> String {
        let ident = syn::Ident::new(&pascal(name), proc_macro2::Span::call_site());
        autumn_macros_support::naming::infer_table_name(&ident)
    }

    #[test]
    fn pluralize_word_copies_agree_on_every_rule() {
        let words = [
            "", "post", "Post", "category", "Category", "day", "key", "box", "buzz", "class",
            "watch", "dish", "person", "child", "man", "woman", "mouse", "goose", "Person",
            "status", "y", "s", "x", "quiz", "address", "toy", "fly",
        ];
        for word in words {
            assert_eq!(
                autumn_macros_support::naming::pluralize_word(word),
                autumn_web::format::pluralize_word(word),
                "pluralize_word copies disagree on {word:?}"
            );
        }
    }

    #[test]
    fn generated_table_matches_model_inference_for_ordinary_names() {
        for name in [
            "post",
            "Post",
            "BlogPost",
            "blog_post",
            "Blog_Post",
            "blogPost",
            "category",
            "Person",
            "blog_person",
            "post2",
            "v2_post",
            "post_v2",
            "HTTPLog",
            "item_box",
        ] {
            assert_eq!(
                pluralize(&snake(name)),
                macro_inferred_table(name),
                "resource {name:?}"
            );
        }
    }

    proptest::proptest! {
        #[test]
        fn pluralize_word_copies_agree(word in "[a-zA-Z]{0,12}") {
            proptest::prop_assert_eq!(
                autumn_macros_support::naming::pluralize_word(&word),
                autumn_web::format::pluralize_word(&word)
            );
        }

        /// Every resource name the model generators accept names the same
        /// table in `schema.rs` as `#[model]` infers from the emitted struct.
        #[test]
        fn accepted_resource_names_round_trip_to_the_inferred_table(
            name in "[a-zA-Z][a-zA-Z0-9_]{0,12}"
        ) {
            proptest::prop_assume!(super::super::model::validate_resource_name(&name).is_ok());
            let refused = super::super::model::validate_table_inference(&name).is_err();
            proptest::prop_assert_eq!(
                refused,
                pluralize(&snake(&name)) != macro_inferred_table(&name),
                "the model generators must refuse exactly the names whose table #[model] cannot infer"
            );
        }
    }
}
