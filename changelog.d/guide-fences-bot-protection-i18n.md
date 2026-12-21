### Fixed

- The bot-protection guide's custom `CaptchaProvider` and the i18n guide's
  `localize_errors` example now compile when copied into an app. The provider
  put `#[cfg(feature = "maud")]` on `widget_markup`, which reads the app's
  features and removed the method (E0046), and returned `&str` from
  `form_field_name`. The i18n example passed a runtime key to `t!`, which
  takes only a literal; it now calls `Locale::t`. A test compiles and runs
  both examples and fails when the guides change without it.
