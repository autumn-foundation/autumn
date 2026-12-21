### Added

- **view (experimental):** a JSON screen names the route its buttons post to
  in the `autumn-view-action` response header
  (`autumn_view::wire::ACTION_PATH_HEADER`); a screen without it posts to
  `autumn_view::DEFAULT_ACTION_PATH`, `/_view/action`. The screen's JSON is
  unchanged, so older clients still decode it. `examples/view-tasks` names
  `/generated/action` on `/generated`, and its GPUI client posts each
  screen's actions to the path that screen named, refusing a value that is
  not a short path on the same app. The crate is unpublished, so the Claude
  plugin has no entry for it yet [no-plugin].
