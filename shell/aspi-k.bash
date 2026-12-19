# aspi-k shell integration for bash — source from ~/.bashrc:
#   source ~/.config/aspi-k/shell/aspi-k.bash
# Emits OSC 7 (cwd), OSC 133 prompt marks (A/B/C/D) and exit codes.

if [[ $- != *i* ]]; then
    return
fi

if [[ -n "${__ASPI_K_BASH_INTEGRATED:-}" ]]; then
    return
fi
__ASPI_K_BASH_INTEGRATED=1

# Per-pane history requested by the app (overrides any ~/.bashrc HISTFILE).
if [[ -n "${ASPI_K_HISTORY_FILE:-}" ]]; then
    HISTFILE="$ASPI_K_HISTORY_FILE"
fi

__aspi_k_emit_shell_env() {
    local conda="${CONDA_DEFAULT_ENV:-}"
    local venv="${VIRTUAL_ENV:-}"
    local state="${conda}|${venv}"
    if [[ "$state" == "${__ASPI_K_SHELL_ENV_STATE:-}" ]]; then
        return
    fi
    if [[ -z "${__ASPI_K_SHELL_ENV_STATE:-}" && -z "$conda" && -z "$venv" ]]; then
        __ASPI_K_SHELL_ENV_STATE="$state"
        return
    fi
    __ASPI_K_SHELL_ENV_STATE="$state"
    local encoded
    encoded=$(printf '%s' "conda=${conda};venv=${venv}" | base64 2>/dev/null | tr -d '\r\n')
    if [[ -n "$encoded" ]]; then
        printf '\033]1337;SetUserVar=aspi_shell_env=%s\007' "$encoded"
    fi
}

__aspi_k_precmd() {
    local ret=$?
    # Flush new commands immediately so history survives an unclean exit.
    if [[ -n "${HISTFILE:-}" ]]; then
        history -a
    fi
    printf '\033]133;D;%s\007' "$ret"
    printf '\033]7;file://%s%s\007' "${HOSTNAME:-localhost}" "$PWD"
    __aspi_k_emit_shell_env
}

__aspi_k_install() {
    PROMPT_COMMAND="__aspi_k_precmd${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
    PS0="\e]133;C\a${PS0:-}"
    PS1="\[\e]133;A\a\]${PS1}\[\e]133;B\a\]"
}

__aspi_k_install
unset -f __aspi_k_install
