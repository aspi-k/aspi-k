# aspi-k shell integration for PowerShell — dot-source from $PROFILE:
#   . "$env:APPDATA\aspi-k\shell\aspi-k.ps1"
# Emits OSC 7 (cwd), OSC 133 prompt marks and exit codes, per-pane PSReadLine
# history, and conda/venv environment state via OSC 1337.

if ($script:__aspi_k_ps_integrated) {
    return
}
$script:__aspi_k_ps_integrated = $true

$script:__aspi_k_esc = [char]27
$script:__aspi_k_bel = [char]7

if ($env:ASPI_K_HISTORY_FILE) {
    try {
        $history_dir = Split-Path -Parent $env:ASPI_K_HISTORY_FILE
        if ($history_dir -and -not (Test-Path -LiteralPath $history_dir)) {
            New-Item -ItemType Directory -Force -Path $history_dir | Out-Null
        }
        if (Get-Command Set-PSReadLineOption -ErrorAction SilentlyContinue) {
            Set-PSReadLineOption -HistorySavePath $env:ASPI_K_HISTORY_FILE -ErrorAction SilentlyContinue
            try {
                Set-PSReadLineOption -HistorySaveStyle SaveIncrementally -ErrorAction Stop
            } catch {
            }
        }
    } catch {
    }
}

function script:__aspi_k_write([string]$text) {
    try {
        [Console]::Out.Write($text)
    } catch {
    }
}

function script:__aspi_k_emit_shell_env {
    $conda = ""
    if ($env:CONDA_DEFAULT_ENV) {
        $conda = $env:CONDA_DEFAULT_ENV
    }
    $venv = ""
    if ($env:VIRTUAL_ENV) {
        $venv = $env:VIRTUAL_ENV
    }
    $state = "$conda|$venv"
    if ($script:__aspi_k_shell_env_state -eq $state) {
        return
    }
    if ($null -eq $script:__aspi_k_shell_env_state -and -not $conda -and -not $venv) {
        $script:__aspi_k_shell_env_state = $state
        return
    }
    $script:__aspi_k_shell_env_state = $state
    $raw = "conda=$conda;venv=$venv"
    $encoded = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($raw))
    script:__aspi_k_write ("{0}]1337;SetUserVar=aspi_shell_env={1}{2}" -f $script:__aspi_k_esc, $encoded, $script:__aspi_k_bel)
}

function script:__aspi_k_emit_cwd {
    try {
        $uri = ([System.Uri]::new($PWD.ProviderPath)).AbsoluteUri
        script:__aspi_k_write ("{0}]7;{1}{2}" -f $script:__aspi_k_esc, $uri, $script:__aspi_k_bel)
    } catch {
    }
}

$script:__aspi_k_orig_prompt = $function:prompt
function global:prompt {
    $exitCode = 0
    if ($LASTEXITCODE -is [int]) {
        $exitCode = $LASTEXITCODE
    } elseif (-not $?) {
        $exitCode = 1
    }
    script:__aspi_k_write ("{0}]133;D;{1}{2}" -f $script:__aspi_k_esc, $exitCode, $script:__aspi_k_bel)
    script:__aspi_k_emit_cwd
    script:__aspi_k_emit_shell_env

    $orig = ""
    if ($script:__aspi_k_orig_prompt) {
        try {
            $result = & $script:__aspi_k_orig_prompt
            if ($null -ne $result) {
                $orig = ($result | Out-String).TrimEnd([char[]]"`r`n")
            }
        } catch {
        }
    }
    if (-not $orig) {
        $orig = "PS $($executionContext.SessionState.Path.CurrentLocation)$('>' * ($nestedPromptLevel + 1)) "
    }
    "{0}]133;A{1}{2}{0}]133;B{1}" -f $script:__aspi_k_esc, $script:__aspi_k_bel, $orig
}
