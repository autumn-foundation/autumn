### Fixed

- **generate scaffold:** the edit page's Delete button now asks for
  confirmation. It used an inline `onclick="return confirm(..)"`, which the
  default CSP (`script-src 'self'`) blocks, so one click or one Enter deleted
  the row with no prompt. It now renders `widgets::confirm_action`'s
  server-rendered dialog, with focus on Cancel. Apps generated before this
  change keep the old markup; swap the delete `<form>` in `edit_form` and the
  `update` 422 branch for `confirm_action` to get the prompt back.
