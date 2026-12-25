# Release pending

Work an earlier session left for the next release. The release reads this before drafting notes, does each item, and deletes its entry in the release commit, or writes in the entry why it waits.

- **Two-line prompts after a resize** (a351006d, K-46): V0.32.0 shipped the release note and `config_version` 49 bump; still waiting on sending the direct reply to the user who reported it (they bought Mole and Pake) with two screenshots (Ghostty on the left, Kaku on the right) showing it is fixed and noting that `config.line_height = 1.0` in `~/.config/kaku/kaku.lua` makes the OpenCode logo match Ghostty. V0.34.0 does not change this: the reply goes out from the maintainer's mail with the two screenshots, which no release step can produce.
