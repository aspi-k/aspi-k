# aspi-k shell integration for zsh — source from ~/.zshrc:
#   source ~/.config/aspi-k/shell/aspi-k.zsh
# Emits OSC 7 (cwd), OSC 133 prompt marks (A/B/C/D) and exit codes.

if [[ -o interactive ]]; then
    if [[ -n "${__ASPI_K_ZSH_INTEGRATED:-}" ]]; then
        return
    fi
    typeset -g __ASPI_K_ZSH_INTEGRATED=1

    # Per-pane history requested by the app (overrides any ~/.zshrc HISTFILE).
    if [[ -n "${ASPI_K_HISTORY_FILE:-}" ]]; then
        HISTFILE="$ASPI_K_HISTORY_FILE"
        # Flush each command promptly so Push to cloud captures the latest one.
        setopt INC_APPEND_HISTORY
    fi

    autoload -Uz add-zsh-hook

    __aspi_k_emit_shell_env() {
        local conda="${CONDA_DEFAULT_ENV:-}"
        local venv="${VIRTUAL_ENV:-}"
        local state="${conda}|${venv}"
        if [[ "$state" == "${__ASPI_K_SHELL_ENV_STATE:-}" ]]; then
            return
        fi
        if [[ -z "${__ASPI_K_SHELL_ENV_STATE:-}" && -z "$conda" && -z "$venv" ]]; then
            typeset -g __ASPI_K_SHELL_ENV_STATE="$state"
            return
        fi
        typeset -g __ASPI_K_SHELL_ENV_STATE="$state"
        local encoded
        encoded=$(printf '%s' "conda=${conda};venv=${venv}" | base64 2>/dev/null | tr -d '\r\n')
        if [[ -n "$encoded" ]]; then
            printf '\033]1337;SetUserVar=aspi_shell_env=%s\007' "$encoded"
        fi
    }

    __aspi_k_precmd() {
        local ret=$?
        printf '\033]133;D;%s\007' "$ret"
        printf '\033]7;file://%s%s\007' "${HOST:-localhost}" "$PWD"
        __aspi_k_emit_shell_env
    }

    __aspi_k_preexec() {
        printf '\033]133;C\007'
    }

    add-zsh-hook precmd __aspi_k_precmd
    add-zsh-hook preexec __aspi_k_preexec

    # A before prompt, B after prompt (zsh %{...%} marks non-printing text).
    PS1=$'%{\e]133;A\a%}'"${PS1}"$'%{\e]133;B\a%}'
fi
