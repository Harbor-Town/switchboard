<#
.SYNOPSIS
Tests install.ps1 on the machine it runs on, which it changes: for a machine made for the test (CI's). Run it as an
administrator. It needs the network: it installs what the installer pins, and starts a real harness.
#>
Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'
$installer = Join-Path $PSScriptRoot 'install.ps1'
$text = Get-Content -Raw $installer
function Pin($name) { if ($text -match "(?m)^\`$$name = '([^']*)'") { $Matches[1] } else { throw "no pin $name" } }
$runnerVersion = Pin 'RunnerVersion'
$nodeVersion = Pin 'NodeVersion'
$prefix = Join-Path $env:ProgramFiles 'Harbor'
$out = Join-Path ([IO.Path]::GetTempPath()) "harbor-install-test-$PID"
New-Item -ItemType Directory -Force -Path $out | Out-Null

$script:n = 0
function Ok($what) { $script:n++; Write-Output "ok $($script:n)  $what" }
function Fail($what, $log) {
    if ($log -and (Test-Path $log)) { Get-Content $log | Write-Output }
    throw "FAILED  $what"
}
# Run an installer as a person would, with what it prints kept in a file. True if it succeeded.
function Install($script, $log, $more, $stdin) {
    $all = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $script) + $more
    $ErrorActionPreference = 'Continue'
    if ($null -ne $stdin) { $stdin | & powershell.exe @all > $log 2>&1 } else { & powershell.exe @all > $log 2>&1 }
    $LASTEXITCODE -eq 0
}

if (Test-Path $prefix) { Fail "this machine already has ${prefix}: the test is for a fresh machine" }

if (-not (Install $installer "$out\dry" @('-DryRun'))) { Fail 'a dry run failed' "$out\dry" }
if (Test-Path $prefix) { Fail 'a dry run changed the machine' }
if (-not (Select-String -Quiet -SimpleMatch (Pin 'RunnerSha256') "$out\dry")) { Fail "the plan does not name the runner's SHA-256" "$out\dry" }
Ok 'a dry run prints the plan and changes nothing'

if (-not (Install $installer "$out\from" @('-DryRun', '-From', 'https://example.invalid/rc/'))) { Fail 'a dry run with -From failed' "$out\from" }
if (-not (Select-String -Quiet -SimpleMatch "https://example.invalid/rc/harbor-runner-$(Pin 'RunnerVersion')-windows-x86_64.zip" "$out\from")) { Fail 'the plan does not download the runner from the folder -From names' "$out\from" }
Ok '-From names the folder the runner comes from, and the pinned file is still the one asked for'

if (Install $installer "$out\args" @('-TokenStdin')) { Fail '-TokenStdin without -Url was taken' }
if (Install $installer "$out\args" @('-Code', 'harbor_e_0')) { Fail '-Code without -Url was taken' }
if (Install $installer "$out\args" @('-Url', 'http://127.0.0.1:9', '-Code', '')) { Fail 'a code of nothing was taken' }
if (Install $installer "$out\args" @('-Url', 'http://127.0.0.1:9', '-Code', 'harbor_e_0', '-TokenStdin')) { Fail 'a code and a token were both taken' }
if (Install $installer "$out\args" @('-Url', 'http://127.0.0.1:9', '-Code', 'harbor_e_0', '-Name', 'other')) { Fail 'a name was taken beside a code' }
if (Test-Path $prefix) { Fail 'options that were refused changed the machine' }
Ok 'options that cannot work together are refused'

# A download that is not the pinned file is never installed.
$tampered = "$out\tampered.ps1"
Set-Content -Path $tampered -Value ($text -replace "(?m)^\`$NodeSha256 = '[^']*'", "`$NodeSha256 = '$('0' * 64)'")
if (Install $tampered "$out\tampered") { Fail 'a Node with another SHA-256 was installed' "$out\tampered" }
if (-not ((Get-Content -Raw "$out\tampered") -match 'is not the file this')) { Fail 'it failed, but not for the SHA-256' "$out\tampered" }
if (Test-Path "$prefix\node") { Fail 'a Node with another SHA-256 was left on the machine' }
Ok 'a download with another SHA-256 is refused and nothing of it is kept'

# The machine's Path as it is kept, with a variable in it, which is to be there still when harbor's folder is added: by the next
# run, which gets as far as the programs.
$environment = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
$key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey($environment, $true)
$before = $key.GetValue('Path', '', 'DoNotExpandEnvironmentNames').TrimEnd(';') + ';%SystemRoot%\harbor-test'
$key.SetValue('Path', $before, 'ExpandString')
$key.Close()

# Any user can make a folder in C:\ProgramData: one that is not the system's or the administrators' is not taken.
$settings = Join-Path $env:ProgramData 'Harbor'
New-Item -ItemType Directory -Path $settings | Out-Null
& icacls.exe $settings /setowner '*S-1-5-32-545' /Q | Out-Null
if (Install $installer "$out\planted") { Fail 'a settings folder that belongs to other users was taken' "$out\planted" }
if (-not ((Get-Content -Raw "$out\planted") -match 'belongs to neither')) { Fail 'it failed, but not for the folder' "$out\planted" }
Remove-Item -Recurse -Force $settings
Ok 'a settings folder that someone else made is refused'

if (-not (Install $installer "$out\first")) { Fail 'the install failed' "$out\first" }
$runner = "$prefix\bin\runner.exe"
if (-not ((& $runner --version) -like "runner $runnerVersion*")) { Fail "the runner is not ${runnerVersion}: $(& $runner --version)" }
if ((& "$prefix\node\node.exe" --version) -ne "v$nodeVersion") { Fail "Node is not $nodeVersion" }
if (-not (Get-ScheduledTask -TaskName HarborRunner -ErrorAction SilentlyContinue)) { Fail 'there is no task' "$out\first" }
if (-not (Select-String -Quiet -SimpleMatch 'not signed in' "$out\first")) { Fail 'it did not say that nothing is signed in' "$out\first" }
Ok "it installs the runner $runnerVersion and Node $nodeVersion, and makes the task"

# The command harbor comes with the runner from 0.4.2 on.
if ([version]$runnerVersion -ge [version]'0.4.2') {
    if (-not ((& "$prefix\command\harbor.exe" --version) -like "harbor $runnerVersion*")) { Fail "harbor is not $runnerVersion" "$out\first" }
    if (-not ((& "$prefix\command\harbor.exe" runner --version) -like "runner $runnerVersion*")) { Fail 'harbor does not reach the runner' "$out\first" }
    if (-not ((& "$prefix\command\harbor.exe" runner config path) -like "$settings\*")) { Fail "harbor runner is not on the machine's own settings: $(& "$prefix\command\harbor.exe" runner config path)" }
    $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey($environment)
    $path = $key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    if ($path -ne "$before;$prefix\command" -or $key.GetValueKind('Path') -ne 'ExpandString') { Fail "the machine's Path was '$before' and is '$path'" }
    Ok 'it puts the command harbor on the machine, and leaves the rest of its Path as it was'
}

if (-not (Install $installer "$out\second")) { Fail 'a second run failed' "$out\second" }
if (-not (Select-String -Quiet -Pattern '^changed      nothing' "$out\second")) { Fail 'a second run changed something' "$out\second" }
Ok 'a second run changes nothing'

# What another user was granted in the settings folder is taken away again.
& icacls.exe $settings /grant '*S-1-5-32-545:(OI)(CI)F' /Q | Out-Null
if (-not (Install $installer "$out\granted")) { Fail 'the run over an opened settings folder failed' "$out\granted" }
if ((& icacls.exe $settings | Out-String) -match 'BUILTIN\\Users') { Fail 'other users kept their way into the settings folder' "$out\granted" }
if (-not (Install $installer "$out\closed")) { Fail 'the run after that failed' "$out\closed" }
if (-not (Select-String -Quiet -Pattern '^changed      nothing' "$out\closed")) { Fail 'a closed settings folder was closed again' "$out\closed" }
Ok 'a settings folder opened to other users is closed again'

# A task of the same name that runs something else (the lab had one from an older set-up) is replaced, not kept.
$other = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\cmd.exe" -Argument '/c exit 0'
Register-ScheduledTask -Force -TaskName HarborRunner -Action $other -User SYSTEM | Out-Null
if (-not (Install $installer "$out\task")) { Fail 'the run over a task of another kind failed' "$out\task" }
if ((Get-ScheduledTask -TaskName HarborRunner).Actions[0].Arguments -notlike '*run.cmd*') { Fail 'a task that runs something else was kept' "$out\task" }
if (-not (Select-String -Quiet -Pattern '^changed      yes' "$out\task")) { Fail 'replacing the task was not reported as a change' "$out\task" }
Ok 'a task of the same name that runs something else is replaced'

# A token the switchboard does not take (here: no switchboard at all) is an error, and leaves nothing signed in.
if (Install $installer "$out\refused" @('-Url', 'http://127.0.0.1:9', '-TokenStdin') 'harbor_r_not-a-token') {
    Fail 'a sign-in that could not have worked was reported as done' "$out\refused"
}
if (-not (Install $installer "$out\third")) { Fail 'the run after a refused sign-in failed' "$out\third" }
if (-not (Select-String -Quiet -SimpleMatch 'not signed in' "$out\third")) { Fail 'a refused sign-in left the runner signed in' "$out\third" }
# The same for a code, and by what the runner says of it: that it was the code it was handed, by standard input.
# The runner pinned here until 0.2.4 is out knows no codes, and then the installer must say so itself.
$old = [version]$runnerVersion -lt [version]'0.2.4'
$byHand = if ($old) { 'is from before codes' } else { 'could not reach the switchboard' }
$byStdin = if ($old) { 'is from before codes' } else { 'no code came on standard input' }
if (Install $installer "$out\refused" @('-Url', 'http://127.0.0.1:9', '-Code', 'harbor_e_not-a-code')) {
    Fail 'a code that could not have worked was reported as done' "$out\refused"
}
if (-not (Select-String -Quiet -SimpleMatch $byHand "$out\refused")) { Fail 'the code failed, but not as a code does' "$out\refused" }
if (Install $installer "$out\refused" @('-Url', 'http://127.0.0.1:9', '-CodeStdin') '') {
    Fail 'a code that never came was reported as done' "$out\refused"
}
if (-not (Select-String -Quiet -SimpleMatch $byStdin "$out\refused")) { Fail 'the code on standard input failed, but not as a code does' "$out\refused" }
if (-not (Install $installer "$out\third")) { Fail 'the run after a refused code failed' "$out\third" }
if (-not (Select-String -Quiet -SimpleMatch 'not signed in' "$out\third")) { Fail 'a refused code left the runner signed in' "$out\third" }
Ok 'a sign-in that fails is an error, and leaves the runner signed out'

# Through cmd: the runner does not yet find `npx` by that name on Windows, where it is npx.cmd.
$env:PATH = "$prefix\node;$env:PATH"
$ErrorActionPreference = 'Continue'
& $runner probe 'cmd /c npx -y opencode-ai@1.19.6 acp' --handshake-only --timeout 300 > "$out\probe" 2>&1
if ($LASTEXITCODE -ne 0) { Fail 'a harness did not start' "$out\probe" }
Ok 'a harness starts on the installed Node'
Write-Output ''
Write-Output "all $($script:n) passed on $([Environment]::OSVersion.VersionString)"
Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $out
