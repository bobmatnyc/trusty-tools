# shellcheck shell=bash
#
# mock_llm_modes.sh — the trusty-code mock LLM names a sandbox launcher may
# pass as TCODE_MOCK_LLM (#12453).
#
# Why: sandbox_assistants_console.sh and sandbox_assistants_chat.sh both take
#   --mock-llm; one list keeps them from drifting, and only mock names may
#   reach a sandboxed daemon, never a real-model setting.
# What: mock_llm_known MODE returns 0 for a listed mode, 1 otherwise.
# Test: scripts/sandbox_assistants_console_selftest.sh (bad-mock),
#   scripts/sandbox_assistants_chat_selftest.sh (bad-mock-llm).

MOCK_LLM_MODES="echo echo-wait echo-slow echo-fanout echo-recall echo-search echo-soak echo-soak-load"

mock_llm_known() {
  # One word only: "echo echo-wait" would otherwise match the list.
  case "$1" in ''|*[!a-z-]*) return 1 ;; esac
  case " $MOCK_LLM_MODES " in
    *" $1 "*) return 0 ;;
    *) return 1 ;;
  esac
}
