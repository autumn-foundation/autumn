pub mod auth_dos;
pub mod auth_timing_test;
#[cfg(feature = "reporting")]
pub mod capsule_password_change_fields;
pub mod captcha_content_type_bypass;
#[cfg(all(feature = "i18n", feature = "tls"))]
pub mod client_cert_locale_prefix;
pub mod cookie_tossing;
pub mod csrf_cookie_tossing;
pub mod csrf_empty_bypass;
pub mod csrf_form_bypass;
pub mod csrf_htmx_advisory;
pub mod csrf_length_timing;
pub mod csrf_path_traversal;
pub mod csrf_timing;
pub mod ctf;
pub mod fallback_middleware_bypass;
#[cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]
pub mod hidden_column_sort_oracle;
pub mod maintenance;
pub mod priced_websocket;
pub mod rate_limit_ipv6_prefix;
pub mod rate_limit_xff_bypass;
pub mod session_exhaustion;
pub mod session_fixation;
pub mod session_logout_race;
pub mod step_up_return_to_redirect;
#[cfg(all(feature = "db", feature = "test-support"))]
pub mod tenant_scope_list_api;
#[cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]
pub mod update_policy_payload;
pub mod upload_content_type_replay;
pub mod ws_cross_site_hijack;
