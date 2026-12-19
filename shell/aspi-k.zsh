# aspi-k shell integration for zsh — source from ~/.zshrc:
#   source ~/.config/aspi-k/shell/aspi-k.zsh
# Emits OSC 7 (cwd), OSC 133 prompt marks (A/B/C/D) and exit codes.

if [[ -o interactive ]]; then
    if [[ -n "${__ASPI_K_ZSH_INTEGRATED:-}" ]]; then
        return
    fi
    typeset -g __ASPI_K_ZSH_INTEGRATED=1

    autoload -Uz add-zsh-hook

    __aspi_k_precmd() {
        local ret=$?
        printf '\033]133;D;%s\007' "$ret"
        printf '\033]7;file://%s%s\007' "${HOST:-localhost}" "$PWD"
    }

    __aspi_k_preexec() {
        printf '\033]133;C\007'
    }

    add-zsh-hook precmd __aspi_k_precmd
    add-zsh-hook preexec __aspi_k_preexec

    # A before prompt, B after prompt (zsh %{...%} marks non-printing text).
    PS1=$'%{\e]133;A\a%}'"${PS1}"$'%{\e]133;B\a%}'
fi
