#!/usr/bin/env bash
# Load Developer ID signing settings for the release scripts.
#
# Source this file and call load_release_signing_env. Do not execute it, and
# do not source the repository .env: that file can contain arbitrary shell
# syntax, and release credentials must never be executed as code.

load_env_value() {
    local name="$1"
    local env_file="$2"
    local value

    value="$(sed -nE "s/^${name}=(.*)$/\\1/p" "$env_file" | tail -n 1)"
    case "$value" in
        \"*\") value="${value:1:${#value}-2}" ;;
        \'*\') value="${value:1:${#value}-2}" ;;
    esac
    printf '%s' "$value"
}

load_release_signing_env() {
    local repo_dir="$1"
    local env_file="$repo_dir/.env"
    local value

    if [[ ! -f "$env_file" ]]; then
        return 0
    fi
    if [[ -z "${LATCH_CODESIGN_IDENTITY:-}" ]]; then
        value="$(load_env_value LATCH_CODESIGN_IDENTITY "$env_file")"
        if [[ -n "$value" ]]; then
            export LATCH_CODESIGN_IDENTITY="$value"
        fi
    fi
    if [[ -z "${LATCH_NOTARY_PROFILE:-}" ]]; then
        value="$(load_env_value LATCH_NOTARY_PROFILE "$env_file")"
        if [[ -n "$value" ]]; then
            export LATCH_NOTARY_PROFILE="$value"
        fi
    fi
}
