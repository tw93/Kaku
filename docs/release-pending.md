# Release pending

Work an earlier session left for the next release. The release reads this before drafting notes, does each item, and deletes its entry in the release commit, or writes in the entry why it waits.

- **Two-line prompts after a resize** (a351006d, K-46): V0.32.0 shipped the release note and `config_version` 49 bump; still waiting on sending the direct reply to the user who reported it (they bought Mole and Pake) with two screenshots (Ghostty on the left, Kaku on the right) showing it is fixed and noting that `config.line_height = 1.0` in `~/.config/kaku/kaku.lua` makes the OpenCode logo match Ghostty.
- **Pure White built-in theme** (#649): Added `Pure White` alongside `Kaku Light`, `Kaku Dark`, and `Pure Black`; next release should note it in the release notes and add `config_update_highlights.tsv` rows under its `config_version` bump if bumped.
