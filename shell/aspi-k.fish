# aspi-k shell integration for fish — source from ~/.config/fish/config.fish:
#   source ~/.config/aspi-k/shell/aspi-k.fish
# Emits OSC 7 (cwd), OSC 133 prompt marks (A/B/C/D) and exit codes.

if status is-interactive; and not set -q __ASPI_K_FISH_INTEGRATED
    set -g __ASPI_K_FISH_INTEGRATED 1

    if set -q ASPI_K_HISTORY_SESSION
        set -g fish_history $ASPI_K_HISTORY_SESSION
    end

    function __aspi_k_emit_shell_env
        set -l conda_name
        if set -q CONDA_DEFAULT_ENV
            set conda_name $CONDA_DEFAULT_ENV
        end
        set -l venv_path
        if set -q VIRTUAL_ENV
            set venv_path $VIRTUAL_ENV
        end
        set -l state "$conda_name|$venv_path"
        if set -q __ASPI_K_SHELL_ENV_STATE; and test "$state" = "$__ASPI_K_SHELL_ENV_STATE"
            return
        end
        if not set -q __ASPI_K_SHELL_ENV_STATE; and test -z "$conda_name"; and test -z "$venv_path"
            set -g __ASPI_K_SHELL_ENV_STATE "$state"
            return
        end
        set -g __ASPI_K_SHELL_ENV_STATE "$state"
        set -l encoded (printf 'conda=%s;venv=%s' "$conda_name" "$venv_path" | base64 2>/dev/null | tr -d '\r\n')
        if test (count $encoded) -gt 0; and test -n "$encoded[1]"
            printf '\e]1337;SetUserVar=aspi_shell_env=%s\a' "$encoded[1]"
        end
    end

    function __aspi_k_postexec --on-event fish_postexec
        printf '\e]133;D;%s\a' $status
        printf '\e]7;file://%s%s\a' (hostname) $PWD
    end

    function __aspi_k_preexec --on-event fish_preexec
        printf '\e]133;C\a'
    end

    if not functions -q __aspi_k_orig_prompt
        if functions -q fish_prompt
            functions -c fish_prompt __aspi_k_orig_prompt
        else
            function __aspi_k_orig_prompt
            end
        end
    end

    function fish_prompt
        __aspi_k_emit_shell_env
        printf '\e]133;A\a'
        __aspi_k_orig_prompt
        printf '\e]133;B\a'
    end
end
