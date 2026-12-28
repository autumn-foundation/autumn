### Fixed

- **generate wizard:** the generated `cancel` route had no button that posted
  to it, and no page linked to the step before it, so a user who saw a mistake
  on the confirm page had no link to fix it. Every page now has a Cancel
  button that asks before it discards the answers, and every page after the
  first step links to the previous step.
