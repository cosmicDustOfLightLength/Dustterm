if not set -q __dustterm_shell_integration_active
    if functions --copy fish_prompt __dustterm_user_fish_prompt >/dev/null 2>&1
        set -g __dustterm_shell_integration_active 1
        set -g __dustterm_prompt_ready 0
        set -g __dustterm_command_active 0
        set -g __dustterm_edit_nonce '__DUSTTERM_EDIT_NONCE__'

        function __dustterm_edit_snapshot
            test "$__dustterm_prompt_ready" = 1; or return
            set -l __ke_line (commandline --current-buffer | string collect)
            if test (string length -- "$__ke_line") -gt 4000
                set -l __ke_version (string escape --style=url -- "$version")
                printf '\e]6977;Dustterm;1;R;%s;fish;input_too_long;%s\a' "$__dustterm_edit_nonce" "$__ke_version"
                commandline --function repaint
                return
            end
            set -l __ke_cursor (commandline --cursor)
            set -l __ke_prediction '?'
            commandline --showing-suggestion >/dev/null 2>&1
            set -l __ke_prediction_status $status
            if test $__ke_prediction_status = 0
                set __ke_prediction 1
            else if test $__ke_prediction_status = 1
                set __ke_prediction 0
            end
            set -l __ke_input (string escape --style=url -- "$__ke_line")
            set -l __ke_cwd (string escape --style=url -- "$PWD")
            set -l __ke_version (string escape --style=url -- "$version")
            printf '\e]6977;Dustterm;1;S;%s;fish;scalar;%s;%s;%s;%s;%s\a' "$__dustterm_edit_nonce" "$__ke_cursor" "$__ke_version" "$__ke_cwd" "$__ke_input" "$__ke_prediction"
            commandline --function repaint
        end

        set -g __dustterm_edit_installed 1
        for __ke_mode in default insert
            if bind --user --mode $__ke_mode \e\[24\;8\~ >/dev/null 2>&1; or bind --preset --mode $__ke_mode \e\[24\;8\~ >/dev/null 2>&1
                set -g __dustterm_edit_installed 0
            end
        end
        if test $__dustterm_edit_installed = 1
            for __ke_mode in default insert
                bind --user --mode $__ke_mode \e\[24\;8\~ __dustterm_edit_snapshot
            end
        end
        printf '\e]6977;Dustterm;1;H;%s;fish;%s;%s\a' "$__dustterm_edit_nonce" "$__dustterm_edit_installed" (string escape --style=url -- "$version")

        function __dustterm_begin_prompt --on-event fish_prompt
            set -l __dustterm_command_status $status
            if test "$__dustterm_command_active" = 1
                printf '\e]133;D;%d\a' $__dustterm_command_status
                set -g __dustterm_command_active 0
            end
            printf '\e]133;A\a'
        end

        function __dustterm_cancel_prompt --on-event fish_cancel
            printf '\e]133;A\a'
        end

        function fish_prompt
            __dustterm_user_fish_prompt
            set -l __dustterm_directory (string escape --style=url -- $PWD)
            set __dustterm_directory (string replace -a '%2F' '/' -- $__dustterm_directory)
            printf '\e]7;file://%s\a' $__dustterm_directory
            printf '\e]133;B\a'
            set -g __dustterm_prompt_ready 1
        end

        function __dustterm_start_command --on-event fish_preexec
            if test "$__dustterm_prompt_ready" = 1
                set -g __dustterm_prompt_ready 0
                set -g __dustterm_command_active 1
                printf '\e]133;C\a'
            end
        end
    end
end
