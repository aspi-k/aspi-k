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

__aspi_k_precmd() {
    local ret=$?
    # Flush new commands immediately so history survives an unclean exit.
    if [[ -n "${HISTFILE:-}" ]]; then
        history -a
    fi
    printf '\033]133;D;%s\007' "$ret"
    printf '\033]7;file://%s%s\007' "${HOSTNAME:-localhost}" "$PWD"
}

__aspi_k_install() {
    PROMPT_COMMAND="__aspi_k_precmd${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
    PS0="\e]133;C\a${PS0:-}"
    PS1="\[\e]133;A\a\]${PS1}\[\e]133;B\a\]"
}

__aspi_k_install
unset -f __aspi_k_install
