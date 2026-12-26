<#
Tests a grimstroke.exe on this Windows computer, by the README's "Install on Windows,
by hand", without a WhatsApp number. It needs Windows PowerShell 5.1 and an ordinary
user, and installs nothing else. Start here, in the folder this file is in:

  powershell -ExecutionPolicy Bypass -File windows-test.ps1

That changes nothing: it says what to do first and which command comes next.

  -Download <folder>         test the grimstroke.exe and grimstroke.exe.sha256 in it
  -Address <url> -Code <c>   with -Download: pair with this product, not the stand-in
  -AfterSignIn               after signing out and in, or a restart
  -StillRunning              after sleep, or after the network was cut
  -Remove                    take it all away again

It never links a number, and refuses to touch a grimstroke it did not install.
ASCII only: Windows PowerShell reads a file without a BOM in the computer's code page.
#>
[CmdletBinding(DefaultParameterSetName = 'Guide')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Test')][string]$Download,
    [Parameter(ParameterSetName = 'Test')][string]$Address,
    [Parameter(ParameterSetName = 'Test')][string]$Code,
    [Parameter(Mandatory, ParameterSetName = 'AfterSignIn')][switch]$AfterSignIn,
    [Parameter(Mandatory, ParameterSetName = 'StillRunning')][switch]$StillRunning,
    [Parameter(Mandatory, ParameterSetName = 'Remove')][switch]$Remove,
    # The script starts itself with this one, to play the product.
    [Parameter(Mandatory, ParameterSetName = 'StandIn')][string]$StandInToken
)
$ErrorActionPreference = 'Stop'

# As in the README.
$g = "$env:LOCALAPPDATA\Programs\grimstroke\grimstroke.exe"
$d = "$env:LOCALAPPDATA\grimstroke"

$programs = Split-Path $g
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$signInLine = "`"$g`" --dir `"$d`" start"
# What this script created, so that it touches nothing else.
$record = "$env:LOCALAPPDATA\grimstroke-test.json"
# Below the ports Windows hands out, so it is still free after a restart.
$standInUrl = 'http://localhost:18437'
$standIn = $null
$failed = 0

# ---------- the stand-in for the product (docs/contract.md) ----------

if ($StandInToken) {
    $listener = New-Object Net.HttpListener
    # An ordinary user may listen on "localhost" and on no other name.
    $listener.Prefixes.Add("$standInUrl/")
    $listener.Start()
    $none = [Threading.CancellationToken]::None
    $buffer = New-Object byte[] (1024 * 1024)
    while ($true) {
        $context = $listener.GetContext()
        try {
            $answer = $context.Response
            $asked = "$($context.Request.HttpMethod) $($context.Request.Url.AbsolutePath)"
            if ($asked -eq 'POST /pair') {
                $answer.ContentType = 'application/json'
                $json = @{ url = $standInUrl; token = $StandInToken } | ConvertTo-Json
                $answer.Close([Text.Encoding]::ASCII.GetBytes($json), $true)
                continue
            }
            if ($asked -ne 'GET /connect') { $answer.StatusCode = 404; $answer.Close(); continue }
            if ($context.Request.Headers['Authorization'] -ne "Bearer $StandInToken") {
                $answer.StatusCode = 401; $answer.Close(); continue
            }
            $socket = $context.AcceptWebSocketAsync('grimstroke.v1').GetAwaiter().GetResult().WebSocket
            while ($socket.State -eq 'Open') {
                $length = 0
                do {
                    $room = New-Object ArraySegment[byte] $buffer, $length, ($buffer.Length - $length)
                    $got = $socket.ReceiveAsync($room, $none).GetAwaiter().GetResult()
                    $length += $got.Count
                } until ($got.EndOfMessage)
                $text = [Text.Encoding]::UTF8.GetString($buffer, 0, $length)
                $reply = $null
                if ($text -eq 'ping') { $reply = 'pong' }
                elseif ($text -match '^\{"type":"handover","seq":(\d+),') {
                    $reply = "{`"type`":`"handover_ack`",`"seq`":$($Matches[1])}"
                }
                if ($reply) {
                    $bytes = New-Object ArraySegment[byte] (, [Text.Encoding]::ASCII.GetBytes($reply))
                    $null = $socket.SendAsync($bytes, 'Text', $true, $none).GetAwaiter().GetResult()
                }
            }
        }
        # grimstroke was killed, or left: wait for the next connection.
        catch { $context.Response.Abort() }
    }
}

function Start-StandIn($token) {
    $script:standIn = Start-Process powershell -WindowStyle Hidden -PassThru -ArgumentList @(
        '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$PSCommandPath`"", '-StandInToken', $token)
    Wait-Until 'the stand-in product to answer' 30 {
        if ($standIn.HasExited) { throw 'the stand-in product could not start; is port 18437 taken?' }
        try { (New-Object Net.Sockets.TcpClient 'localhost', 18437).Close(); $true } catch { $false }
    }
}

function Stop-StandIn {
    if ($standIn -and -not $standIn.HasExited) { $standIn.Kill(); $standIn.WaitForExit() }
    $script:standIn = $null
}

# The `run` that stays behind would hold this script's own output open, and whoever
# captures it, as a coding agent does, would wait until grimstroke ends.
function Protect-Output {
    $k = Add-Type -PassThru -Name Handles -Namespace Win -MemberDefinition @'
[DllImport("kernel32.dll")] public static extern IntPtr GetStdHandle(int which);
[DllImport("kernel32.dll")] public static extern bool SetHandleInformation(IntPtr handle, uint mask, uint flags);
'@
    # Input, output and error: HANDLE_FLAG_INHERIT off.
    foreach ($which in -10, -11, -12) { $null = $k::SetHandleInformation($k::GetStdHandle($which), 1, 0) }
}

# ---------- what it says ----------

# Its output may be pasted into a public issue.
function Say($line) {
    foreach ($private in @(@($env:LOCALAPPDATA, '%LOCALAPPDATA%'), @($env:USERPROFILE, '%USERPROFILE%'),
            @($Address, '<address>'), @($Code, '<code>'))) {
        if ($private[0]) { $line = $line -replace [regex]::Escape($private[0]), $private[1] }
    }
    Write-Host $line
}

# A step the rest builds on is -Needed.
function Step($name, [scriptblock]$body, [switch]$Needed) {
    try { & $body; Say "PASS  $name" }
    catch {
        $script:failed++
        Say "FAIL  $name"
        Say "      $($_.Exception.Message)"
        if ($Needed) { throw 'the other steps need this one' }
    }
}

function Wait-Until($what, $seconds, [scriptblock]$condition) {
    $until = (Get-Date).AddSeconds($seconds)
    while (-not (& $condition)) {
        if ((Get-Date) -gt $until) { throw "waited $seconds s for $what" }
        Start-Sleep -Milliseconds 500
    }
}

function Show-Computer {
    $windows = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
    $policy = Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\CI\Policy' -ErrorAction SilentlyContinue
    $state = switch ($policy.VerifiedAndReputablePolicyState) {
        0 { 'off' } 1 { 'on' } 2 { 'evaluation' } default { 'not on this Windows' }
    }
    Say 'Write these down in the issue:'
    Say "  Windows: $((Get-CimInstance Win32_OperatingSystem).Caption) $($windows.DisplayVersion), build $($windows.CurrentBuild).$($windows.UBR)"
    Say "  Smart App Control: $state"
    if ($ExecutionContext.SessionState.LanguageMode -ne 'FullLanguage') {
        throw 'Windows limits what scripts may do here, as Smart App Control can. Follow the README by hand.'
    }
    $me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    $admin = $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    Say "  Running as: $(if ($admin) { 'an ADMINISTRATOR; the laptop test is for an ordinary user' } else { 'an ordinary user' })"
    Say ''
}

# ---------- grimstroke ----------

# Its last line, as an object.
function Invoke-Grimstroke {
    $said = & $g --dir $d @args | Select-Object -Last 1
    $line = if ($said) { $said | ConvertFrom-Json }
    if ($LASTEXITCODE -ne 0) { throw "grimstroke $($args[0]) ended with $LASTEXITCODE`: $($line.msg) $($line.why)" }
    $line
}

function Wait-Connected($seconds = 90) {
    Wait-Until 'status to say running and product_connected' $seconds {
        $now = Invoke-Grimstroke status
        $now.running -and $now.product_connected
    }
}

function Get-SignInValue { (Get-ItemProperty $runKey -ErrorAction SilentlyContinue).grimstroke }

# Every grimstroke on the computer, once each is known to be the one under test.
function Get-Ours {
    $all = @(Get-CimInstance Win32_Process -Filter "Name = 'grimstroke.exe'")
    foreach ($one in $all) {
        $itsDir = "--dir `"?$([regex]::Escape($d))`"? "
        if ($one.ExecutablePath -ne $g -or $one.CommandLine -notmatch $itsDir) {
            throw 'another grimstroke is running on this computer. Nothing was done to it.'
        }
    }
    $all
}

function Get-Run {
    $run = @(Get-Ours | Where-Object CommandLine -Match ' run$')
    if ($run.Count -ne 1) { throw "$($run.Count) grimstroke run in the background, not 1" }
    $run[0]
}

# With a session, `start` would reach WhatsApp and removal would strand the device.
function Assert-NoNumber {
    if (Test-Path "$d\session.sqlite*") {
        throw 'a number is linked here. This test is without one: unlink it from the product first.'
    }
}

function Start-Grimstroke { Assert-NoNumber; Invoke-Grimstroke start }

# The README's way, which ends every grimstroke on the computer.
function Stop-Grimstroke {
    Assert-NoNumber
    if (-not (Get-Ours)) { return }
    taskkill /IM grimstroke.exe /F | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "taskkill ended with $LASTEXITCODE" }
    Wait-Until 'grimstroke to end' 10 { -not (Get-Process grimstroke -ErrorAction SilentlyContinue) }
}

# As Windows does at sign-in: this very line, with a console of its own.
function Invoke-SignInLine {
    Assert-NoNumber
    $code = (New-Object -ComObject WScript.Shell).Run((Get-SignInValue), 1, $true)
    if ($code -ne 0) { throw "the sign-in line ended with $code" }
}

function Assert-NoWindow {
    $id = (Get-Run).ProcessId
    # In another process, since a process has one console and this one keeps its own.
    $window = Start-Job -ArgumentList $id {
        param($id)
        $k = Add-Type -PassThru -Name Console -Namespace Win -MemberDefinition @'
[DllImport("kernel32.dll")] public static extern bool FreeConsole();
[DllImport("kernel32.dll")] public static extern bool AttachConsole(uint id);
[DllImport("kernel32.dll")] public static extern IntPtr GetConsoleWindow();
'@
        $null = $k::FreeConsole()
        if (-not $k::AttachConsole($id)) { 'unknown' } else { $k::GetConsoleWindow().ToInt64() }
    } | Receive-Job -Wait -AutoRemoveJob
    if ("$window" -ne '0') { throw "its console has a window ($window)" }
}

# ---------- what this script created ----------

function Get-Created($path) { "$((Get-Item $path).CreationTimeUtc.Ticks)" }

function Save-Record($saved) { $saved | ConvertTo-Json | Set-Content $record }

# Which process it is, to tell later whether it is another one.
function Save-Run($saved) {
    $run = Get-Run
    $saved.run = "$($run.ProcessId) $($run.CreationDate.ToUniversalTime().Ticks)"
    Save-Record $saved
}

function Get-Record {
    if (-not (Test-Path $record)) { throw 'this script has nothing installed here. Nothing was changed.' }
    $saved = Get-Content $record -Raw | ConvertFrom-Json
    foreach ($folder in @(@($programs, $saved.programs), @($d, $saved.data))) {
        if ((Test-Path $folder[0]) -and (Get-Created $folder[0]) -ne $folder[1]) {
            throw "$($folder[0]) is not the one this script made. Nothing was changed."
        }
    }
    $value = Get-SignInValue
    if ($value -and $value -ne $signInLine) { throw 'the sign-in value is not the one of this test. Nothing was changed.' }
    Assert-NoNumber
    $null = Get-Ours
    $saved
}

function Assert-NothingThere {
    $there = @(@($programs, $d) | Where-Object { Test-Path $_ })
    if (Get-SignInValue) { $there += 'the sign-in value "grimstroke"' }
    if (Get-Process grimstroke -ErrorAction SilentlyContinue) { $there += 'a running grimstroke' }
    if (Test-Path $record) { throw 'an earlier test is still here: run this with -Remove first. Nothing was changed.' }
    if ($there) { throw "grimstroke is already on this computer: $($there -join ', '). Nothing was changed." }
}

# ---------- the parts ----------

$again = 'powershell -ExecutionPolicy Bypass -File windows-test.ps1'

function Show-Guide {
    Say 'Only a person can do these first. Write down what Windows shows, word for word.'
    Say '  1. With a browser, download grimstroke.exe and grimstroke.exe.sha256 into one folder.'
    Say '  2. Double-click grimstroke.exe. It is not signed, so SmartScreen may warn: look under'
    Say '     "More info", then choose "Don''t run". With Smart App Control on it may be blocked.'
    Say '     A black window that opens and closes at once means nothing held it back.'
    Say '  3. Go on with the test, naming that folder:'
    Say "       $again -Download <folder>"
    Say '     To pair with a real product, add: -Address <its address> -Code <the code it shows>'
}

function Show-Rest([bool]$real) {
    Say ''
    Say 'It is still installed, for what only a person can do. In this order:'
    Say '  1. Look: no grimstroke window is open.'
    Say '  2. Sign out and in. Did a window stay, or a prompt show? Then:'
    Say "       $again -AfterSignIn"
    Say '  3. Restart the computer and sign in. The same questions and the same command.'
    Say '  4. Put it to sleep for five minutes and wake it up. Then:'
    Say "       $again -StillRunning"
    if ($real) { Say '  5. Turn the network off for two minutes and on again. Then the same command.' }
    else { Say '  5. Cutting the network shows nothing with the stand-in: it needs -Address and -Code.' }
    Say '  6. Take it all away:'
    Say "       $again -Remove"
    if ($real) { Say '     and remove this computer in the product. Never link a number during this test.' }
}

function Test-Install {
    if ([bool]$Address -ne [bool]$Code) { throw '-Address and -Code go together.' }
    Assert-NothingThere
    $from = (Resolve-Path $Download).ProviderPath
    $token = [guid]::NewGuid().ToString('N')

    Push-Location $from
    try {
        Step 'the checksum is True' -Needed {
            if (-not ((Get-FileHash grimstroke.exe).Hash -eq (-split (Get-Content grimstroke.exe.sha256))[0])) { throw 'it is False' }
        }
        $marked = Get-Item grimstroke.exe -Stream Zone.Identifier -ErrorAction SilentlyContinue
        if ($marked) {
            Step 'Unblock-File takes the mark of a download off' {
                Unblock-File grimstroke.exe
                if (Get-Item grimstroke.exe -Stream Zone.Identifier -ErrorAction SilentlyContinue) { throw 'it is still there' }
            }
        }
        else { Say 'SKIP  Unblock-File: Windows has no mark on this file, so no browser downloaded it' }
    }
    finally { Pop-Location }

    Step 'the two folders, which other users cannot read' -Needed {
        mkdir "$env:LOCALAPPDATA\Programs\grimstroke", "$env:LOCALAPPDATA\grimstroke" | Out-Null
        Save-Record @{ programs = Get-Created $programs; data = Get-Created $d; token = $token; real = [bool]$Address; run = '' }
        # Everyone, Authenticated Users, Users.
        $others = (Get-Acl $d).GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]) |
            Where-Object { $_.IdentityReference.Value -in 'S-1-1-0', 'S-1-5-11', 'S-1-5-32-545' }
        if ($others) { throw 'other users have access' }
    }
    $saved = Get-Record
    Step 'the program is copied and starts' -Needed {
        Copy-Item "$from\grimstroke.exe" $programs
        if ((Invoke-Grimstroke status).paired -ne $false) { throw 'status does not say it is not paired' }
    }
    Step 'it pairs with the product' -Needed {
        if ($Address) { $null = Invoke-Grimstroke pair $Address $Code }
        else {
            Start-StandIn $token
            $null = Invoke-Grimstroke pair $standInUrl 'K7QM2XWD'
        }
        if (-not (Invoke-Grimstroke status).paired) { throw 'status does not say it is paired' }
    }
    Step 'autostart on sets the sign-in value' {
        $null = Invoke-Grimstroke autostart on
        if ((Get-SignInValue) -ne $signInLine) { throw "it is: $(Get-SignInValue)" }
    }
    Step 'start leaves it running and connected' -Needed { $null = Start-Grimstroke; Wait-Connected }
    Step 'it has no window' { Assert-NoWindow }
    Step 'a second run is refused, and a second start gives up' {
        $first = (Get-Run).ProcessId
        Assert-NoNumber
        $run = Start-Process $g "--dir `"$d`" run" -WindowStyle Hidden -PassThru
        # Without it the exit code is lost.
        $null = $run.Handle
        if (-not $run.WaitForExit(15000)) { $run.Kill(); throw 'the second run was not refused' }
        if ($run.ExitCode -ne 1) { throw "the second run ended with $($run.ExitCode)" }
        $second = (Start-Grimstroke).pid
        Wait-Until 'the second start to give up' 15 { -not (Get-Process -Id $second -ErrorAction SilentlyContinue) }
        if ((Get-Run).ProcessId -ne $first) { throw 'the first one is gone' }
        Wait-Connected 5
    }
    if (-not $Address) {
        Step 'it reconnects after the product goes away and comes back' {
            Stop-StandIn
            Wait-Until 'status to say the product is gone' 30 { -not (Invoke-Grimstroke status).product_connected }
            Start-StandIn $token
            Wait-Connected
        }
    }
    Step 'killed, the sign-in line brings it back, connected and with no window' {
        Stop-Grimstroke
        if ((Invoke-Grimstroke status).running) { throw 'status says it still runs' }
        Invoke-SignInLine
        Wait-Connected
        Assert-NoWindow
    }
    Step 'the update: end it, copy the program over, start it, still paired' {
        Stop-Grimstroke
        Copy-Item "$from\grimstroke.exe" $programs
        $null = Start-Grimstroke
        Wait-Connected
    }
    Save-Run $saved
    Show-Rest ([bool]$Address)
}

function Test-Later([bool]$newProcess) {
    $saved = Get-Record
    if (-not $saved.real) { Start-StandIn $saved.token }
    # Right after a cut it can still count a dead connection as one: that takes 90 s.
    elseif (-not $newProcess) { Say 'Waiting 95 seconds, for a dead connection to show.'; Start-Sleep 95 }
    Step 'it is running and connected' -Needed { Wait-Connected 120 }
    Step $(if ($newProcess) { 'it was started again since the last check' } else { 'it is the same process as before' }) {
        $run = Get-Run
        $same = "$($run.ProcessId) $($run.CreationDate.ToUniversalTime().Ticks)" -eq $saved.run
        if ($same -eq $newProcess) { throw $(if ($same) { 'it is the same process: nobody signed out' } else { 'it is another one' }) }
    }
    Step 'it has no window' { Assert-NoWindow }
    Save-Run $saved
}

function Test-Removal {
    $null = Get-Record
    # A test that stopped half-way may have no program to ask.
    if (Test-Path $g) {
        Step 'autostart off removes the sign-in value' -Needed {
            $null = Invoke-Grimstroke autostart off
            if (Get-SignInValue) { throw 'it is still there' }
        }
    }
    Step 'it ends, and both folders can be deleted' -Needed {
        Stop-Grimstroke
        @($programs, $d) | Where-Object { Test-Path $_ } | Remove-Item -Recurse -Force
    }
    Step 'nothing is left behind' {
        Remove-Item $record
        Assert-NothingThere
    }
}

try {
    Show-Computer
    Protect-Output
    switch ($PSCmdlet.ParameterSetName) {
        'Guide' { Show-Guide }
        'Test' { Test-Install }
        'AfterSignIn' { Test-Later $true }
        'StillRunning' { Test-Later $false }
        'Remove' { Test-Removal }
    }
}
catch {
    $failed++
    Say "STOP  $($_.Exception.Message)"
}
finally { Stop-StandIn }
if ($PSCmdlet.ParameterSetName -ne 'Guide') { Say ''; Say $(if ($failed) { 'RESULT: failed' } else { 'RESULT: passed' }) }
exit [int]($failed -gt 0)
