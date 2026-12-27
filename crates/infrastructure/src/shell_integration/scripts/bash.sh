if [[ ${__dustterm_shell_integration_active-0} != 1 ]]; then
    __dustterm_prompt_declaration=$(declare -p PROMPT_COMMAND 2>/dev/null) || __dustterm_prompt_declaration=
    __dustterm_prompt_flags=${__dustterm_prompt_declaration#declare -}
    __dustterm_prompt_flags=${__dustterm_prompt_flags%% *}
    case $__dustterm_prompt_flags in
        *r*|*A*) return 0 ;;
    esac

    __dustterm_report_directory() {
        local __dustterm_dir_status=$?
        local LC_ALL=C
        local __dustterm_directory=$PWD __dustterm_uri= __dustterm_char __dustterm_encoded __dustterm_index
        for ((__dustterm_index=0; __dustterm_index<${#__dustterm_directory}; __dustterm_index++)); do
            __dustterm_char=${__dustterm_directory:__dustterm_index:1}
            case $__dustterm_char in
                [a-zA-Z0-9/._~-]) __dustterm_uri+=$__dustterm_char ;;
                *)
                    builtin printf -v __dustterm_encoded '%02X' "'$__dustterm_char"
                    __dustterm_uri+=%${__dustterm_encoded: -2}
                    ;;
            esac
        done
        builtin printf '\e]7;file://%s\a' "$__dustterm_uri"
        return "$__dustterm_dir_status"
    }

    __dustterm_return_status() {
        return "$1"
    }

    __dustterm_prompt_string_declaration=$(declare -p PS1 2>/dev/null) || __dustterm_prompt_string_declaration=
    __dustterm_prompt_string_flags=${__dustterm_prompt_string_declaration#declare -}
    __dustterm_prompt_string_flags=${__dustterm_prompt_string_flags%% *}
    __dustterm_can_install_osc133=1
    if [[ -n $(trap -p DEBUG) ]]; then
        __dustterm_can_install_osc133=0
    fi
    case $__dustterm_prompt_string_flags in
        *r*) __dustterm_can_install_osc133=0 ;;
    esac

    if [[ $__dustterm_can_install_osc133 != 1 ]]; then
        __dustterm_shell_integration_active=1
        case $__dustterm_prompt_flags in
            *a*)
                PROMPT_COMMAND=("${PROMPT_COMMAND[@]}" __dustterm_report_directory)
                ;;
            *)
                __dustterm_user_prompt_command=${PROMPT_COMMAND-}
                PROMPT_COMMAND='__dustterm_dir_cmd_status=$?; if [[ -n ${__dustterm_user_prompt_command-} ]]; then __dustterm_return_status "$__dustterm_dir_cmd_status"; eval "$__dustterm_user_prompt_command"; fi; __dustterm_report_directory; __dustterm_return_status "$__dustterm_dir_cmd_status"'
                ;;
        esac
    else
        __dustterm_shell_integration_active=1
    __dustterm_prompt_ready=0
    __dustterm_command_active=0
    __dustterm_command_status=0
    __dustterm_edit_nonce='__DUSTTERM_EDIT_NONCE__'
    __dustterm_edit_pid=$BASHPID

    __dustterm_edit_encode() {
        local LC_ALL=C __ke_text=$1 __ke_char __ke_hex __ke_i
        __dustterm_edit_encoded=
        for ((__ke_i=0; __ke_i<${#__ke_text}; __ke_i++)); do
            __ke_char=${__ke_text:__ke_i:1}
            case $__ke_char in
                [a-zA-Z0-9/._~-]) __dustterm_edit_encoded+=$__ke_char ;;
                *)
                    builtin printf -v __ke_hex '%02X' "'$__ke_char"
                    __dustterm_edit_encoded+=%${__ke_hex: -2}
                    ;;
            esac
        done
    }

    __dustterm_edit_within_limit() {
        local LC_ALL=C __ke_scalar
        (( ${#1} <= 16000 )) || return 1
        __ke_scalar=${1//[$'\200'-$'\277']/}
        (( ${#__ke_scalar} <= 4000 ))
    }

    __dustterm_edit_snapshot() {
        local __ke_status=$? __ke_line __ke_cwd __ke_version __ke_prefix __ke_cursor
        [[ $BASHPID == "$__dustterm_edit_pid" && ${__dustterm_prompt_ready-0} == 1 ]] || return "$__ke_status"
        if ! __dustterm_edit_within_limit "$READLINE_LINE"; then
            __dustterm_edit_encode "$BASH_VERSION"
            builtin printf '\e]6977;Dustterm;1;R;%s;bash;input_too_long;%s\a' "$__dustterm_edit_nonce" "$__dustterm_edit_encoded"
            return "$__ke_status"
        fi
        __ke_prefix=${READLINE_LINE:0:READLINE_POINT}
        local LC_ALL=C
        __ke_cursor=${#__ke_prefix}
        __dustterm_edit_encode "$READLINE_LINE"; __ke_line=$__dustterm_edit_encoded
        __dustterm_edit_encode "$PWD"; __ke_cwd=$__dustterm_edit_encoded
        __dustterm_edit_encode "$BASH_VERSION"; __ke_version=$__dustterm_edit_encoded
        builtin printf '\e]6977;Dustterm;1;S;%s;bash;byte;%s;%s;%s;%s;0\a' "$__dustterm_edit_nonce" "$__ke_cursor" "$__ke_version" "$__ke_cwd" "$__ke_line"
        return "$__ke_status"
    }

    __dustterm_edit_install() {
        local __ke_map __ke_flag __ke_listing __ke_rollback
        local -a __ke_installed_maps=()
        for __ke_map in emacs-standard vi-insert vi-command; do
            for __ke_flag in -p -s -X; do
                __ke_listing=$(builtin bind -m "$__ke_map" "$__ke_flag" 2>/dev/null) || return 1
                case $__ke_listing in *'"\e[24;8~":'*) return 1 ;; esac
            done
        done
        for __ke_map in emacs-standard vi-insert vi-command; do
            if ! builtin bind -m "$__ke_map" -x '"\e[24;8~":__dustterm_edit_snapshot' 2>/dev/null; then
                for __ke_rollback in "${__ke_installed_maps[@]}"; do
                    builtin bind -m "$__ke_rollback" -r '\e[24;8~' 2>/dev/null || :
                done
                return 1
            fi
            __ke_installed_maps+=("$__ke_map")
        done
    }
    __dustterm_edit_installed=0
    if __dustterm_edit_install; then __dustterm_edit_installed=1; fi
    __dustterm_edit_encode "$BASH_VERSION"
    builtin printf '\e]6977;Dustterm;1;H;%s;bash;%s;%s\a' "$__dustterm_edit_nonce" "$__dustterm_edit_installed" "$__dustterm_edit_encoded"

    __dustterm_capture_status() {
        __dustterm_command_status=$?
        __dustterm_prompt_ready=0
    }

    __dustterm_finish_prompt() {
        if [[ ${__dustterm_command_active-0} == 1 ]]; then
            builtin printf '\e]133;D;%s\a' "${__dustterm_command_status-1}"
            __dustterm_command_active=0
        fi
        __dustterm_report_directory
        PS1=${PS1-'\s-\v\$ '}
        PS1=${PS1#'\[\e]133;A\a\]'}
        case ${PS1-} in
            *'\[\e]133;B\a\]'*) ;;
            *) PS1=${PS1-'\s-\v\$ '}'\[\e]133;B\a\]' ;;
        esac
        builtin printf '\e]133;A\a'
        __dustterm_prompt_ready=1
    }

    __dustterm_debug() {
        case ${BASH_COMMAND-} in
            __dustterm_capture_status*|__dustterm_finish_prompt*|__dustterm_debug*|__dustterm_edit_*) return 0 ;;
        esac
        if [[ ${__dustterm_prompt_ready-0} == 1 ]]; then
            __dustterm_prompt_ready=0
            __dustterm_command_active=1
            builtin printf '\e]133;C\a'
        fi
        return 0
    }

    case $__dustterm_prompt_flags in
        *a*)
            PROMPT_COMMAND=(__dustterm_capture_status "${PROMPT_COMMAND[@]}" __dustterm_finish_prompt)
            trap '__dustterm_debug' DEBUG
            ;;
        *)
            __dustterm_user_prompt_command=${PROMPT_COMMAND-}
            PROMPT_COMMAND='__dustterm_capture_status; if [[ -n ${__dustterm_user_prompt_command-} ]]; then eval "$__dustterm_user_prompt_command"; fi; __dustterm_finish_prompt'
            trap '__dustterm_debug' DEBUG
            ;;
    esac
    fi
fi
