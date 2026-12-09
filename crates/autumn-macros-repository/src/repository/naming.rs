//! Name helpers: snake case and broadcast topic formats.

use proc_macro2::TokenStream;
use quote::quote;

pub(crate) fn to_snake_case(name: &str) -> String {
    let mut result = String::new();
    for (i, ch) in name.chars().enumerate() {
        if ch.is_uppercase() {
            if i > 0 {
                result.push('_');
            }
            result.push(ch.to_ascii_lowercase());
        } else {
            result.push(ch);
        }
    }
    result
}

pub(super) fn generate_topic_format(
    topic: &str,
    record_ident: &TokenStream,
) -> syn::Result<TokenStream> {
    let mut format_str = String::new();
    let mut args = Vec::new();
    let mut chars = topic.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '{' {
            let mut field = String::new();
            let mut closed = false;
            while let Some(&next_ch) = chars.peek() {
                if next_ch == '}' {
                    chars.next();
                    closed = true;
                    break;
                }
                field.push(chars.next().unwrap());
            }
            if closed {
                let trimmed = field.trim();
                if trimmed.is_empty() {
                    return Err(syn::Error::new(
                        proc_macro2::Span::call_site(),
                        "empty topic placeholder '{}' is not allowed",
                    ));
                }
                let field_ident = syn::parse_str::<syn::Ident>(trimmed).map_err(|e| {
                    syn::Error::new(
                        proc_macro2::Span::call_site(),
                        format!("invalid field name '{trimmed}' in topic placeholder: {e}"),
                    )
                })?;
                format_str.push_str("{}");
                args.push(quote! { ::autumn_web::repository::DisplayTopicField::to_topic_string(&#record_ident.#field_ident) });
            } else {
                format_str.push('{');
                format_str.push_str(&field);
            }
        } else {
            format_str.push(ch);
        }
    }
    let output = if args.is_empty() {
        quote! { ::std::string::ToString::to_string(#format_str) }
    } else {
        quote! { ::std::format!(#format_str, #(#args),*) }
    };
    Ok(output)
}

/// [`generate_topic_format`] for a site that only *borrows* the topic.
///
/// A topic with no `{` is emitted as its own `&'static str` literal rather than
/// `ToString::to_string(literal)`, so publishing on a static topic (the default:
/// the table name) no longer allocates a fresh copy of it per broadcast; any
/// other topic is `generate_topic_format`'s owned `String`. The two arms have
/// different types, so splice this only where the topic is read by reference
/// (`&__topic`, `__prev != __topic`, a `format!` argument) — never into a
/// `String`-typed slot (`Option<String>` previous topics, the `(String, String)`
/// delete tuples, a `Value::String` context entry).
pub(super) fn generate_topic_ref(
    topic: &str,
    record_ident: &TokenStream,
) -> syn::Result<TokenStream> {
    if topic.contains('{') {
        generate_topic_format(topic, record_ident)
    } else {
        Ok(quote! { #topic })
    }
}
