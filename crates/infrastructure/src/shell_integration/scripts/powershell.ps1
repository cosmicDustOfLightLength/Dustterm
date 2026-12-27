if ($global:__dustterm_shell_integration_active) {
    return
}

$getKeyHandler = Get-Command Get-PSReadLineKeyHandler -ErrorAction SilentlyContinue
if (-not $getKeyHandler) {
    return
}
$handler = @(if ($getKeyHandler.Parameters.ContainsKey('Chord')) {
    & $getKeyHandler -Chord Enter
} else {
    & $getKeyHandler | Where-Object { $_.Key -eq 'Enter' }
})
if ($handler.Count -ne 1 -or $handler[0].Function -ne 'AcceptLine') {
    return
}

$global:__dustterm_shell_integration_active = $true
$global:__dustterm_prompt_ready = $false
$global:__dustterm_command_active = $false
$global:__dustterm_original_prompt = ${function:prompt}

function global:ConvertTo-DusttermEditingField([string]$Value) {
    return [Uri]::EscapeDataString($Value).Replace('!', '%21').Replace("'", '%27').Replace('(', '%28').Replace(')', '%29').Replace('*', '%2A')
}

$global:__dustterm_edit_nonce = '__DUSTTERM_EDIT_NONCE__'
$global:__dustterm_edit_pid = $PID
$editingChord = 'Ctrl+Alt+Shift+F12'
$editingHandler = @(if ($getKeyHandler.Parameters.ContainsKey('Chord')) {
    & $getKeyHandler -Chord $editingChord
} else {
    & $getKeyHandler | Where-Object { $_.Key -match 'Ctrl' -and $_.Key -match 'Alt' -and $_.Key -match 'Shift' -and $_.Key -match 'F12$' }
})
$editingInstalled = 0
if ($editingHandler.Count -eq 0) {
    Set-PSReadLineKeyHandler -Chord $editingChord -ScriptBlock {
        if ($PID -ne $global:__dustterm_edit_pid -or -not $global:__dustterm_prompt_ready) { return }
        $line = ''
        $cursor = 0
        [Microsoft.PowerShell.PSConsoleReadLine]::GetBufferState([ref]$line, [ref]$cursor)
        if ($line.Length -gt 4000) {
            $tooLong = $line.Length -gt 8000
            if (-not $tooLong) {
                $pairs = [regex]::Matches($line, '[\uD800-\uDBFF][\uDC00-\uDFFF]').Count
                $tooLong = ($line.Length - $pairs) -gt 4000
            }
            if ($tooLong) {
                [Console]::Write("$([char]27)]6977;Dustterm;1;R;$global:__dustterm_edit_nonce;powershell;input_too_long;$(ConvertTo-DusttermEditingField $PSVersionTable.PSVersion.ToString())`a")
                return
            }
        }
        $directory = '-'
        if ($PWD.Provider.Name -eq 'FileSystem') { $directory = ConvertTo-DusttermEditingField $PWD.ProviderPath }
        $prediction = '?'
        $readLineOptions = Get-PSReadLineOption
        if (-not $readLineOptions.PSObject.Properties['PredictionSource'] -or [string]$readLineOptions.PredictionSource -eq 'None') { $prediction = '0' }
        [Console]::Write("$([char]27)]6977;Dustterm;1;S;$global:__dustterm_edit_nonce;powershell;utf16;$cursor;$(ConvertTo-DusttermEditingField $PSVersionTable.PSVersion.ToString());$directory;$(ConvertTo-DusttermEditingField $line);$prediction`a")
    } -BriefDescription 'DusttermReadEditingSnapshot' -LongDescription 'Read the current line without editing or executing it'
    $editingInstalled = 1
}
[Console]::Write("$([char]27)]6977;Dustterm;1;H;$global:__dustterm_edit_nonce;powershell;$editingInstalled;$(ConvertTo-DusttermEditingField $PSVersionTable.PSVersion.ToString())`a")

Set-PSReadLineKeyHandler -Chord Enter -ScriptBlock {
    if ($global:__dustterm_prompt_ready -and -not $global:__dustterm_command_active) {
        [Console]::Write("$([char]27)]133;C`a")
        $global:__dustterm_prompt_ready = $false
        $global:__dustterm_command_active = $true
    }
    [Microsoft.PowerShell.PSConsoleReadLine]::AcceptLine()
} -BriefDescription 'DusttermAcceptLine' -LongDescription 'Emit OSC 133 before accepting an interactive command'

function global:prompt {
    $commandSucceeded = $?
    $promptText = [string](& $global:__dustterm_original_prompt)
    $prefix = ''

    if ($global:__dustterm_command_active) {
        if ($commandSucceeded) {
            $prefix = "$([char]27)]133;D;0`a"
        } else {
            $prefix = "$([char]27)]133;D`a"
        }
        $global:__dustterm_command_active = $false
    }

    if ($PWD.Provider.Name -eq 'FileSystem') {
        $directory = $PWD.ProviderPath.Replace('\', '/')
        if ($directory -match '^[A-Za-z]:/') {
            $directory = '/' + $directory
        }
        $encodedDirectory = [Uri]::EscapeDataString($directory).Replace('%2F', '/')
        $prefix += "$([char]27)]7;file://$encodedDirectory`a"
    }

    $global:__dustterm_prompt_ready = $true
    return $prefix + "$([char]27)]133;A`a" + $promptText + "$([char]27)]133;B`a"
}
