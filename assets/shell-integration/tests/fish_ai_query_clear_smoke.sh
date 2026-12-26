#!/usr/bin/env bash

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
source "$SCRIPT_DIR/common.sh"

fail() {
  echo "fish_ai_query_clear: $*" >&2
  exit 1
}

tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/kaku-fish-ai-query.XXXXXX")"
cleanup() {
  rm -rf "$tmp_dir"
}
trap cleanup EXIT

HOME="$tmp_dir/home"
mkdir -p "$HOME"

vendor_dir="$tmp_dir/vendor"
create_stub_vendor_dir "$vendor_dir"

setup_out=""
setup_status=0
setup_out="$(
  HOME="$HOME" \
  KAKU_INIT_INTERNAL=1 \
  KAKU_SKIP_TOOL_BOOTSTRAP=1 \
  KAKU_SKIP_TERMINFO_BOOTSTRAP=1 \
  KAKU_VENDOR_DIR="$vendor_dir" \
  bash "$REPO_ROOT/assets/shell-integration/setup_fish.sh" --update-only 2>&1
)" || setup_status=$?
if [[ "$setup_status" -ne 0 ]]; then
  echo "$setup_out" >&2
  fail "setup_fish.sh failed with exit $setup_status"
fi

# Bash expands backticks and $(...) in an unquoted heredoc while generating the
# fish files, so an unescaped one runs as a command and setup still exits 0
# (the zsh form of this was #450).
if grep -Fq ": command not found" <<<"$setup_out"; then
  echo "$setup_out" >&2
  fail "setup_fish.sh ran a command while generating its files"
fi

kaku_fish="$HOME/.config/kaku/fish/kaku.fish"
[[ -f "$kaku_fish" ]] || fail "managed init file not created at $kaku_fish"
grep -Fq 'if begin; test $_kaku_in_kaku = 1; or set -q KAKU_PROMPT_EVERYWHERE; end; and command -q starship' \
  "$kaku_fish" \
  || fail "generated kaku.fish did not preserve the runtime Kaku session guard"
grep -Fq 'set -l capability_file "$HOME/.config/kaku/ai_inline_capability"' \
  "$kaku_fish" \
  || fail "generated kaku.fish did not read the inline AI capability"
grep -Fq "string replace -a '%' '%25' -- \$PWD" \
  "$kaku_fish" \
  || fail "generated kaku.fish did not percent-encode OSC 7 paths"

if command -v fish >/dev/null 2>&1; then
  fish_bin="$(command -v fish)"
  special_dir="$tmp_dir/a%b c#d?e"
  mkdir -p "$special_dir"
  expected_special_dir="$(cd "$special_dir" && pwd -P)"
  expected_special_enc="${expected_special_dir//%/%25}"
  expected_special_enc="${expected_special_enc// /%20}"
  expected_special_enc="${expected_special_enc//#/%23}"
  expected_special_enc="${expected_special_enc//\?/%3F}"
  osc7_special="$(env HOME="$HOME" TERM_PROGRAM=Kaku SPECIAL_DIR="$expected_special_dir" "$fish_bin" --no-config -c '
    source "$HOME/.config/kaku/fish/kaku.fish" >/dev/null
    cd "$SPECIAL_DIR"
    __kaku_osc7
  ')"
  [[ "$osc7_special" == $'\e]7;file://'*$expected_special_enc$'\e\\' ]] \
    || fail "fish OSC 7 did not percent-encode special path characters: $osc7_special"
  mouse_reset="$(env HOME="$HOME" TERM_PROGRAM=Kaku "$fish_bin" --no-config -c '
    source "$HOME/.config/kaku/fish/kaku.fish" >/dev/null
    __kaku_semantic_precmd
  ')"
  [[ "$mouse_reset" == $'\e[?1000;1002;1003;1004;1005;1006;1007;1016l\e[?25h\e]133;A;redraw=1\a' ]] \
    || fail "prompt did not reset stale mouse/focus reporting and show the cursor before its marker"

  command_status="$(env HOME="$HOME" TERM_PROGRAM=Kaku "$fish_bin" --no-config -c '
    source "$HOME/.config/kaku/fish/kaku.fish" >/dev/null
    false
    emit fish_postexec false
  ')"
  # Through the event, as an interactive fish fires it: the handler has to be
  # registered for fish_postexec and see the command's status there.
  [[ "$command_status" == $'\e]133;D;1\a' ]] \
    || fail "a finished command did not report its exit status through fish_postexec"

  outside_reset="$(env HOME="$HOME" TERM_PROGRAM=Apple_Terminal "$fish_bin" --no-config -c '
    source "$HOME/.config/kaku/fish/kaku.fish" >/dev/null
    set -gx TMUX ""
    set -gx KAKU_SESSION 1
    __kaku_semantic_precmd
  ')"
  [[ "$outside_reset" == $'\e]133;A;redraw=1\a' ]] \
    || fail "mouse hook changed a different terminal"

  starship_stub_dir="$tmp_dir/starship-bin"
  starship_marker="$tmp_dir/starship-initialized"
  mkdir -p "$starship_stub_dir"
  cp /dev/null "$starship_marker"
  cat >"$starship_stub_dir/starship" <<'EOF'
#!/usr/bin/env bash
if [[ "${1:-}" == "init" ]]; then
  printf 'echo initialized >> "$KAKU_STARSHIP_TEST_MARKER"\n'
fi
EOF
  chmod +x "$starship_stub_dir/starship"

  env \
    HOME="$HOME" \
    TERM_PROGRAM="Apple_Terminal" \
    KAKU_STARSHIP_TEST_MARKER="$starship_marker" \
    PATH="$starship_stub_dir:/usr/bin:/bin" \
    "$fish_bin" --no-config "$kaku_fish"
  [[ ! -s "$starship_marker" ]] \
    || fail "generated kaku.fish initialized Starship outside Kaku"

  env \
    HOME="$HOME" \
    TERM_PROGRAM="Kaku" \
    KAKU_STARSHIP_TEST_MARKER="$starship_marker" \
    PATH="$starship_stub_dir:/usr/bin:/bin" \
    "$fish_bin" --no-config "$kaku_fish"
  [[ "$(cat "$starship_marker")" == "initialized" ]] \
    || fail "generated kaku.fish did not initialize Starship inside Kaku"
else
  echo "warning: fish not found; skipping runtime Starship guard check" >&2
fi

function_body="$(
  awk '
    /^function __kaku_ai_query_execute$/ { in_fn = 1 }
    in_fn { print }
    in_fn && /^end$/ { exit }
  ' "$kaku_fish"
)"

[[ "$function_body" == *'if __kaku_set_ai_user_var kaku_ai_query ""; and __kaku_set_ai_user_var kaku_ai_query "[mode:$mode] $query"'* ]] \
  || fail "kaku_ai_query user var is missing or not mode-tagged"
[[ "$function_body" == *'commandline -r ""'* ]] \
  || fail "submitted # query buffer is not cleared"

sequence_ok="$(
  awk '
    /^function __kaku_ai_query_execute$/ { in_fn = 1 }
    in_fn && /if __kaku_set_ai_user_var kaku_ai_query ""; and __kaku_set_ai_user_var kaku_ai_query "\[mode:\$mode\] \$query"/ { saw_user_var = 1 }
    in_fn && saw_user_var && /commandline -r ""/ { saw_clear = 1 }
    in_fn && saw_clear && /commandline -f repaint/ { print "ok"; exit }
    in_fn && /^end$/ { exit }
  ' "$kaku_fish"
)"

[[ "$sequence_ok" == "ok" ]] \
  || fail "expected query send -> commandline clear -> repaint order"

echo "fish_ai_query_clear smoke test passed"
