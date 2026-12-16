# aspi-k shell integration for fish — source from ~/.config/fish/config.fish:
#   source ~/.config/aspi-k/shell/aspi-k.fish
# Emits OSC 7 (cwd), OSC 133 prompt marks (A/B/C/D) and exit codes.

if status is-interactive
    function __aspi_k_postexec --on-event fish_postexec
        printf '\e]133;D;%s\a' $status
        printf '\e]7;file://%s%s\a' (hostname) $PWD
    end

    function __aspi_k_preexec --on-event fish_preexec
        printf '\e]133;C\a'
    end

    if not functions -q __aspi_k_orig_prompt
        functions -c fish_prompt __aspi_k_orig_prompt
    end

    function fish_prompt
        printf '\e]133;A\a'
        __aspi_k_orig_prompt
        printf '\e]133;B\a'
    end
end
