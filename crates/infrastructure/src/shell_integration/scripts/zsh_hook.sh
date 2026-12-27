if [[ -o interactive && ${__dustterm_shell_integration_active-0} != 1 ]]; then
    typeset -g __dustterm_shell_integration_active=1
    typeset -g __dustterm_prompt_ready=0
    typeset -g __dustterm_command_active=0
    typeset -g __dustterm_edit_nonce='__DUSTTERM_EDIT_NONCE__'

    __dustterm_edit_encode() {
        emulate -L zsh
        local LC_ALL=C __ke_text=$1 __ke_char __ke_hex
        local -i __ke_i
        __dustterm_edit_encoded=
        for ((__ke_i=1; __ke_i<=${#__ke_text}; __ke_i++)); do
            __ke_char=${__ke_text[__ke_i]}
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
        emulate -L zsh
        local LC_ALL=C __ke_scalar
        (( ${#1} <= 16000 )) || return 1
        __ke_scalar=${1//[$'\200'-$'\277']/}
        (( ${#__ke_scalar} <= 4000 ))
    }

    __dustterm_edit_snapshot() {
        local __ke_unit=byte __ke_line __ke_cwd __ke_version
        [[ ${__dustterm_prompt_ready-0} == 1 ]] || return 0
        if ! __dustterm_edit_within_limit "$BUFFER"; then
            __dustterm_edit_encode "$ZSH_VERSION"
            builtin printf '\e]6977;Dustterm;1;R;%s;zsh;input_too_long;%s\a' "$__dustterm_edit_nonce" "$__dustterm_edit_encoded"
            zle redisplay
            return 0
        fi
        [[ -o multibyte ]] && __ke_unit=scalar
        __dustterm_edit_encode "$BUFFER"; __ke_line=$__dustterm_edit_encoded
        __dustterm_edit_encode "$PWD"; __ke_cwd=$__dustterm_edit_encoded
        __dustterm_edit_encode "$ZSH_VERSION"; __ke_version=$__dustterm_edit_encoded
        builtin printf '\e]6977;Dustterm;1;S;%s;zsh;%s;%s;%s;%s;%s;0\a' "$__dustterm_edit_nonce" "$__ke_unit" "$CURSOR" "$__ke_version" "$__ke_cwd" "$__ke_line"
        zle redisplay
    }

    typeset -g __dustterm_edit_installed=1
    for __ke_map in emacs viins vicmd; do
        __ke_binding=$(bindkey -M "$__ke_map" $'\e[24;8~')
        [[ $__ke_binding == *' undefined-key' ]] || __dustterm_edit_installed=0
    done
    if [[ $__dustterm_edit_installed == 1 ]]; then
        zle -N __dustterm_edit_snapshot
        for __ke_map in emacs viins vicmd; do
            bindkey -M "$__ke_map" $'\e[24;8~' __dustterm_edit_snapshot
        done
    fi
    __dustterm_edit_encode "$ZSH_VERSION"
    builtin printf '\e]6977;Dustterm;1;H;%s;zsh;%s;%s\a' "$__dustterm_edit_nonce" "$__dustterm_edit_installed" "$__dustterm_edit_encoded"

    __dustterm_report_directory() {
        local LC_ALL=C
        local __dustterm_directory=$PWD __dustterm_uri= __dustterm_char __dustterm_encoded
        local -i __dustterm_index
        for ((__dustterm_index=1; __dustterm_index<=${#__dustterm_directory}; __dustterm_index++)); do
            __dustterm_char=${__dustterm_directory[__dustterm_index]}
            case $__dustterm_char in
                [a-zA-Z0-9/._~-]) __dustterm_uri+=$__dustterm_char ;;
                *)
                    builtin printf -v __dustterm_encoded '%02X' "'$__dustterm_char"
                    __dustterm_uri+=%${__dustterm_encoded: -2}
                    ;;
            esac
        done
        builtin printf '\e]7;file://%s\a' "$__dustterm_uri"
    }

    __dustterm_capture_prompt_status() {
        local command_status=$?
        if [[ ${__dustterm_command_active-0} == 1 ]]; then
            print -rn -- $'\e]133;D;'"$command_status"$'\a'
            __dustterm_command_active=0
        fi
        return 0
    }

    __dustterm_finish_prompt() {
        __dustterm_report_directory
        PS1=${PS1-}
        PS1=${PS1#$'%{\e]133;A\a%}'}
        case ${PS1-} in
            *'133;B'*) ;;
            *) PS1="${PS1-}"$'%{\e]133;B\a%}' ;;
        esac
        builtin printf '\e]133;A\a'
        __dustterm_prompt_ready=1
    }

    __dustterm_start_command() {
        if [[ ${__dustterm_prompt_ready-0} == 1 ]]; then
            __dustterm_prompt_ready=0
            __dustterm_command_active=1
            print -rn -- $'\e]133;C\a'
        fi
        return 0
    }

    typeset -ga precmd_functions preexec_functions
    precmd_functions=(__dustterm_capture_prompt_status ${precmd_functions:#__dustterm_capture_prompt_status})
    precmd_functions+=(__dustterm_finish_prompt)
    preexec_functions=(__dustterm_start_command ${preexec_functions:#__dustterm_start_command})
fi
