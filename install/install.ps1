<#
.SYNOPSIS
Makes this Windows machine a Harbor runner: the machine where agents live. Run it as an administrator:

    powershell -ExecutionPolicy Bypass -File install.ps1 -Url https://switchboard.example

.DESCRIPTION
It does the same things in the same order every time, and a second run changes only what is not yet as it should be:

  1. checks the machine;
  2. downloads Node, which the harnesses run on, and keeps it only if it is the file pinned below;
  3. downloads the runner, and keeps it only if it is the file pinned below. The command harbor comes with it from
     0.4.2 on, and a new terminal finds both by their names;
  4. makes the folder the runner keeps its settings and its token in, which only administrators and the system read;
  5. signs the runner in to the switchboard, when -Url is given;
  6. runs it as a task that starts with the machine, once it is signed in.

Everything it downloads is named below with its SHA-256, so this file says exactly what ends up on the machine.
-DryRun prints what it would do and changes nothing. A token or a code is never printed and never written by this
script, and is handed to `runner login` by its standard input, never on a command line.

Windows has no sandbox for agents yet. A runner here hosts no agent until that is chosen with -Unrestricted, and its
agents then run as the system account, able to do anything on this machine.

.PARAMETER Url
The switchboard to sign in to. `runner login` then shows a short code and a page to type it into, in a browser on
any machine. Without -Url the machine is set up and nothing is signed in.
.PARAMETER Code
With -Url: the code that "Add a machine" in the Harbor app gave. Nothing is typed anywhere: the machine becomes a
runner of whoever asked for the code, under the name they gave it there. A code works once, and for some minutes.
Other users of this machine can read a command line while it runs: where that matters, use -CodeStdin.
.PARAMETER CodeStdin
The same, with the code on standard input.
.PARAMETER Name
The runner's name in its org (default: the machine's name). Not with a code, which has its name.
.PARAMETER Harness
What an agent that names no harness runs on: claude, codex, gemini, opencode, or a command line.
.PARAMETER TokenStdin
With -Url: the runner is already made, and its token is on standard input.
.PARAMETER From
The folder the runner is downloaded from, such as a release candidate's on GitHub (default: its release's folder on
dl.harbor.town). It is still kept only if it is the file pinned below.
.PARAMETER Unrestricted
Let agents run on this machine with no sandbox.
.PARAMETER DryRun
Print the plan and stop.
#>
[CmdletBinding()]
param(
    [string]$Url = '',
    [string]$Code = '',
    [switch]$CodeStdin,
    [string]$Name = '',
    [string]$Harness = '',
    [switch]$TokenStdin,
    [string]$From = '',
    [switch]$Unrestricted,
    [switch]$DryRun
)
Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

# What is installed. Only install/pins.sh changes these lines, and `pins.sh --check` compares them with the lists
# their publishers serve.
$RunnerVersion = '0.4.0'
$RunnerSha256 = 'f4e46203b042141682e3e4a2f05ccf623ac23235a9db626ddf9045046094ee76'
$NodeVersion = '22.12.0'
$NodeSha256 = '2b8f2256382f97ad51e29ff71f702961af466c4616393f767455501e6aece9b8'
$RunnerFrom = 'https://dl.harbor.town/harbor'
$NodeFrom = 'https://nodejs.org/dist'

# Where it goes. Programs are where only an administrator can change them; settings, the token and the log are in a
# folder closed to everyone but administrators and the system.
$Prefix = Join-Path $env:ProgramFiles 'Harbor'
$Home_ = Join-Path $env:ProgramData 'Harbor'
$Task = 'HarborRunner'
$RunnerExe = Join-Path $Prefix 'bin\runner.exe'
# In a folder of its own, which goes on the Path: the runner's own command would act on the settings of whoever types it.
$HarborExe = Join-Path $Prefix 'command\harbor.exe'
$NodeDir = Join-Path $Prefix 'node'

function Step($text) { Write-Output ''; Write-Output "== $text" }
function Die($text) { throw "install.ps1: $text" }

# How the sign-in is handed over, which is one way at most.
if ($PSBoundParameters.ContainsKey('Code') -and -not $Code) { Die '-Code needs the code' }
if ($PSBoundParameters.ContainsKey('From') -and -not $From.TrimEnd('/')) { Die '-From needs the folder the runner is in' }
$Given = @(if ($Code) { 'Code' }; if ($CodeStdin) { 'CodeStdin' }; if ($TokenStdin) { 'TokenStdin' })
if ($Given.Count -gt 1) { Die "-$($Given[0]) and -$($Given[1]) are two ways to sign in: give one" }
$Given = if ($Given.Count) { $Given[0] } else { '' }
if ($Given -and -not $Url) { Die "-$Given needs -Url: the switchboard it is for" }
if ($Given -like 'Code*' -and $Name) { Die '-Name is not for a machine added with a code: its name was given where the code was asked for' }
# A runner from before 0.2.4 knows no codes, and would sign in by the browser instead. Until this file pins a later
# one, it refuses a code; pins.sh then leaves this check with nothing to refuse, and it goes.
if ($Given -like 'Code*' -and [version]$RunnerVersion -lt [version]'0.2.4') { Die "this installer pins the runner $RunnerVersion, which is from before codes. Use the installer of a release from 0.2.4 on: harbor-install-<version>-windows.ps1 among its files" }
if ($env:OS -ne 'Windows_NT') { Die 'this is the installer for Windows. On Linux use install.sh; on a Mac, computer.sh' }
if ([Environment]::Is64BitOperatingSystem -and -not [Environment]::Is64BitProcess) { Die 'this is a 32-bit PowerShell on a 64-bit Windows: run the installer from the 64-bit one' }
if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64') { Die "there is no runner for a $($env:PROCESSOR_ARCHITECTURE) Windows machine: only x86_64" }
# The runner is downloaded over TLS 1.3 and nothing older, which Windows has from Windows 11 and Server 2022 on.
if ([Environment]::OSVersion.Version.Build -lt 20348) { Die 'this Windows is too old to download the runner, which needs TLS 1.3: Windows 11 or Windows Server 2022, or later' }

$RunnerFile = "harbor-runner-$RunnerVersion-windows-x86_64"
$RunnerUrl = if ($From) { "$($From.TrimEnd('/'))/$RunnerFile.zip" } else { "$RunnerFrom/$RunnerVersion/$RunnerFile.zip" }
$NodeFile = "node-v$NodeVersion-win-x64"
$NodeUrl = "$NodeFrom/v$NodeVersion/$NodeFile.zip"

Step 'The plan'
Write-Output "machine      $($env:PROCESSOR_ARCHITECTURE), $([Environment]::OSVersion.VersionString)"
Write-Output "node         $NodeUrl"
Write-Output "  sha256     $NodeSha256"
Write-Output "  into       $NodeDir"
Write-Output "runner       $RunnerUrl"
Write-Output "  sha256     $RunnerSha256"
Write-Output "  into       $RunnerExe"
Write-Output "command      harbor, from 0.4.2 on: $HarborExe, and its folder at the end of the machine's Path"
Write-Output "settings     $Home_"
Write-Output "runs as      the system account"
Write-Output "agents       $(if ($Unrestricted) { 'run with no sandbox' } else { 'none until -Unrestricted is chosen: Windows has no sandbox' })"
$How = switch ($Given) { 'TokenStdin' { ', with the token on standard input' } 'CodeStdin' { ', with the code on standard input' } 'Code' { ', with the code given' } default { '' } }
Write-Output "sign-in      $(if ($Url) { $Url } else { 'none: set up only' })$How"
Write-Output "task         $Task"
if ($DryRun) {
    Write-Output ''
    Write-Output 'A dry run: nothing was changed.'
    exit 0
}
$me = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Die 'run this as an administrator: it installs programs and makes a task'
}

$script:Changed = $false
# TLS 1.2 and 1.3, by their numbers: the name of 1.3 is missing from the oldest .NET this may run on.
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType](3072 -bor 12288)

# Download a file, and keep it only if it is the one pinned.
function Fetch($from, $sha256, $file) {
    try { Invoke-WebRequest -Uri $from -OutFile $file -UseBasicParsing } catch { Die "could not download ${from}: $_" }
    $got = (Get-FileHash -Algorithm SHA256 -Path $file).Hash.ToLower()
    if ($got -ne $sha256) {
        Remove-Item -Force $file
        Die "$from is not the file this installer pins: its SHA-256 is $got, not $sha256. Nothing of it was installed"
    }
}

# What is installed is remembered by its SHA-256, so a second run downloads nothing.
function Installed($stamp, $sha256) { (Test-Path $stamp) -and ((Get-Content -Raw $stamp).Trim() -eq $sha256) }

# The runner, with its settings in this installer's folder and its token in a file there, whoever runs it.
function Runner {
    & $RunnerExe @args
    if ($LASTEXITCODE -ne 0) { Die "runner $($args -join ' ') failed ($LASTEXITCODE)" }
}

# Windows does not let a program that is running be replaced, and stopping the task does not wait for what it
# started: so stop it, and wait until nothing of this installer's programs still runs.
# All but the `harbor update` that started this one, which waits for it to end.
function StopRunner {
    Stop-ScheduledTask -TaskName $Task -ErrorAction SilentlyContinue
    $until = (Get-Date).AddSeconds(30)
    do {
        $ours = @(Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith("$Prefix\", [StringComparison]::OrdinalIgnoreCase) -and "$($_.Id)" -ne $env:HARBOR_UPDATING })
        if ($ours.Count -eq 0) { return }
        if ((Get-Date) -ge $until) { $ours | Stop-Process -Force -ErrorAction SilentlyContinue }
        Start-Sleep -Milliseconds 200
    } while ((Get-Date) -lt $until.AddSeconds(10))
    Die "programs in $Prefix are still running and could not be stopped: $(($ours | ForEach-Object { $_.Path }) -join ', ')"
}

$work = Join-Path ([IO.Path]::GetTempPath()) "harbor-install-$PID"
New-Item -ItemType Directory -Force -Path $work, $Prefix, (Join-Path $Prefix 'bin'), (Split-Path $HarborExe) | Out-Null
try {
    Step "2. Node $NodeVersion"
    $stamp = Join-Path $Prefix 'node.sha256'
    if ((Installed $stamp $NodeSha256) -and (Test-Path (Join-Path $NodeDir 'node.exe'))) {
        Write-Output 'already installed'
    }
    else {
        Fetch $NodeUrl $NodeSha256 (Join-Path $work 'node.zip')
        StopRunner
        if (Test-Path $stamp) { Remove-Item -Force $stamp }
        if (Test-Path $NodeDir) { Remove-Item -Recurse -Force $NodeDir }
        Expand-Archive -Path (Join-Path $work 'node.zip') -DestinationPath $work
        Move-Item -Path (Join-Path $work $NodeFile) -Destination $NodeDir
        Set-Content -Encoding ASCII -Path $stamp -Value $NodeSha256
        Write-Output "installed in $NodeDir"
        $script:Changed = $true
    }
    & (Join-Path $NodeDir 'node.exe') --version | Out-Null
    if ($LASTEXITCODE -ne 0) { Die 'this Node does not start on this machine' }

    Step "3. The runner $RunnerVersion"
    $stamp = Join-Path $Prefix 'runner.sha256'
    # with-harbor: this release came with the command harbor, so one that is gone is fetched again.
    $with = Join-Path $Prefix 'with-harbor'
    if ((Installed $stamp $RunnerSha256) -and (Test-Path $RunnerExe) -and (-not (Test-Path $with) -or (Test-Path $HarborExe))) {
        Write-Output 'already installed'
    }
    else {
        Fetch $RunnerUrl $RunnerSha256 (Join-Path $work 'runner.zip')
        StopRunner
        if (Test-Path $stamp) { Remove-Item -Force $stamp }
        Expand-Archive -Path (Join-Path $work 'runner.zip') -DestinationPath $work
        Copy-Item -Force -Path (Join-Path $work "$RunnerFile\runner.exe") -Destination $RunnerExe
        if (Test-Path $with) { Remove-Item -Force $with }
        $harbor = Join-Path $work "$RunnerFile\harbor.exe"
        if (Test-Path $harbor) {
            # One that runs cannot be written over, and can be moved aside: it is deleted now, or by the next update.
            $aside = "$HarborExe.old"
            if (Test-Path $aside) { Remove-Item -Force $aside }
            if (Test-Path $HarborExe) { Move-Item -Path $HarborExe -Destination $aside }
            Copy-Item -Force -Path $harbor -Destination $HarborExe
            Remove-Item -Force $aside -ErrorAction SilentlyContinue
            Set-Content -Encoding ASCII -Path $with -Value $RunnerVersion
        }
        Set-Content -Encoding ASCII -Path $stamp -Value $RunnerSha256
        Write-Output "installed in $(Join-Path $Prefix 'bin')"
        $script:Changed = $true
    }
    & $RunnerExe --version | Out-Null
    if ($LASTEXITCODE -ne 0) { Die 'this runner does not start on this machine' }
    if (Test-Path $HarborExe) {
        & $HarborExe --version | Out-Null
        if ($LASTEXITCODE -ne 0) { Die 'the command harbor does not start on this machine' }
        # At the end, so that no program people had by one of these names is replaced. Read and written as it is kept,
        # with the variables in it: what .NET's own call gives has them filled in, and written back they would stay so.
        $bin = Split-Path $HarborExe
        $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('SYSTEM\CurrentControlSet\Control\Session Manager\Environment', $true)
        try {
            $path = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
            if (@($path -split ';' | ForEach-Object { $_.TrimEnd('\') }) -notcontains $bin) {
                $key.SetValue('Path', "$($path.TrimEnd(';'));$bin", [Microsoft.Win32.RegistryValueKind]::ExpandString)
                # Windows tells the programs that are open of a change made by this call, and of none made above.
                [Environment]::SetEnvironmentVariable('HarborInstalled', '1', 'Machine')
                [Environment]::SetEnvironmentVariable('HarborInstalled', $null, 'Machine')
                Write-Output 'a new terminal finds the command harbor'
                $script:Changed = $true
            }
        }
        finally { $key.Close() }
        $other = Get-Command harbor -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($other -and $other.Source -ne $HarborExe) { Write-Output "$($other.Source) is another program called harbor, and is found first: Harbor's is $HarborExe" }
    }

    Step '4. The settings folder'
    # Open to the system account (S-1-5-18) and administrators (S-1-5-32-544) alone, by their ids, which are the same
    # in every language of Windows. Any user can make a folder in C:\ProgramData, so one that is here already is taken
    # only if it and all in it belong to those two: what another user left there would be run as the system account.
    $trusted = 'S-1-5-18', 'S-1-5-32-544'
    function Owner($path) { (Get-Acl -LiteralPath $path).GetOwner([Security.Principal.SecurityIdentifier]).Value }
    if (Test-Path $Home_) {
        $others = @(@(Get-Item -Force -LiteralPath $Home_) + @(Get-ChildItem -Force -Recurse -LiteralPath $Home_) |
                Where-Object { $trusted -notcontains (Owner $_.FullName) })
        if ($others.Count -gt 0) {
            Die "$($others[0].FullName) belongs to neither the system account nor the administrators, so this installer did not make it. Look at what is in $Home_, remove it, and run this again"
        }
    }
    else {
        New-Item -ItemType Directory -Path $Home_ | Out-Null
        & icacls.exe $Home_ /setowner '*S-1-5-32-544' /Q | Out-Null
        if ($LASTEXITCODE -ne 0) { Die "could not give $Home_ to the administrators" }
        $script:Changed = $true
        Write-Output 'made'
    }
    # The whole list of who may do what is written, not added to: nothing granted there before is kept.
    function Closed {
        $acl = Get-Acl -LiteralPath $Home_
        $rules = @($acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]) | ForEach-Object {
                "$($_.IdentityReference.Value) $($_.AccessControlType) $([int]$_.FileSystemRights) $([int]$_.InheritanceFlags) $([int]$_.PropagationFlags)"
            } | Sort-Object)
        $acl.AreAccessRulesProtected -and (($rules -join ';') -eq 'S-1-5-18 Allow 2032127 3 0;S-1-5-32-544 Allow 2032127 3 0')
    }
    if (Closed) {
        Write-Output 'already closed to all but the system account and administrators'
    }
    else {
        $acl = New-Object Security.AccessControl.DirectorySecurity
        $acl.SetAccessRuleProtection($true, $false)
        foreach ($id in $trusted) {
            $who = New-Object Security.Principal.SecurityIdentifier($id)
            $acl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule($who, 'FullControl', 'ContainerInherit, ObjectInherit', 'None', 'Allow')))
        }
        Set-Acl -LiteralPath $Home_ -AclObject $acl
        if (-not (Closed)) { Die "could not close $Home_ to other users" }
        # And what is in it has that list and no other.
        if (@(Get-ChildItem -Force -LiteralPath $Home_).Count -gt 0) {
            & icacls.exe (Join-Path $Home_ '*') /reset /T /C /Q | Out-Null
            if ($LASTEXITCODE -ne 0) { Die "could not close what is in $Home_ to other users" }
        }
        $script:Changed = $true
        Write-Output 'closed to all but the system account and administrators'
    }
    $env:HARBOR_HOME = $Home_
    $env:HARBOR_TOKEN_STORE = 'file'
    $env:PATH = "$NodeDir;$env:PATH"

    Step '5. Sign-in'
    # Whether the runner is signed in, by what it says of itself. If it cannot say, that is an error, not a no.
    function SignedIn {
        $settings = & $RunnerExe config show | Out-String
        if ($LASTEXITCODE -ne 0) { Die 'the runner could not read its settings' }
        if ($settings -match 'signed in as runner') { return $true }
        if ($settings -match 'not signed in') { return $false }
        Die "the runner did not say whether it is signed in: $settings"
    }
    if (SignedIn) {
        (& $RunnerExe config show)[1]
        # A token handed to a machine that is signed in already would be dropped, and the machine not moved.
        if ($Given -eq 'TokenStdin') { Die "this machine is signed in already, so the token was not used. To sign it in anew: `"$RunnerExe`" logout (with HARBOR_HOME=$Home_ and HARBOR_TOKEN_STORE=file), then this again" }
        # A code is not an error here: the same line run again, after a run that signed in and then failed, must
        # finish the machine. Signing out for it would lose the machine, as a code that was used adds no other.
        if ($Given -like 'Code*') { Write-Output 'signed in already, so the code was not used. If it is this machine''s own, it is spent; if not, withdraw it where it was asked for' }
        elseif ($Url) { Write-Output "signed in already, so -Url was not used. To sign in elsewhere, sign out first: runner logout" }
    }
    elseif (-not $Url) {
        Write-Output 'not signed in, as no -Url was given. To sign in: run this again with -Url <switchboard>'
    }
    elseif ($Given) {
        # By standard input, so that a code is on no command line but the one this was started with.
        $how = if ($Given -eq 'TokenStdin') { '--token-stdin' } else { '--code-stdin' }
        # Where the console speaks UTF-8, Windows PowerShell begins what it pipes to a program with a byte-order mark,
        # and runners up to 0.4.0 take that for the first character of the code. What is piped to this can begin with
        # one too.
        $what = if ($Given -eq 'Code') { $Code } else { [Console]::In.ReadToEnd().TrimStart([char]0xFEFF).Trim() }
        $speaks = [Console]::InputEncoding
        if ($speaks.GetPreamble().Length) { [Console]::InputEncoding = New-Object Text.UTF8Encoding $false }
        try { $what | & $RunnerExe login --url $Url $how } finally {
            if ($speaks.GetPreamble().Length) { [Console]::InputEncoding = $speaks }
        }
        if ($LASTEXITCODE -ne 0) { Die "the sign-in failed ($LASTEXITCODE)" }
        $script:Changed = $true
    }
    else {
        if ($Name) { Runner login --url $Url --no-browser --name $Name } else { Runner login --url $Url --no-browser }
        $script:Changed = $true
    }
    if ($Harness) {
        Runner config set harness $Harness
        Write-Output "harness: $Harness"
    }
    if ($Unrestricted) {
        Runner config set sandbox off
        Write-Output 'agents run with no sandbox'
    }

    Step '6. The task'
    $runCmd = Join-Path $Prefix 'run.cmd'
    $run = @(
        '@echo off'
        "set `"HARBOR_HOME=$Home_`""
        'set "HARBOR_TOKEN_STORE=file"'
        "set `"PATH=$NodeDir;%PATH%`""
        "set `"LOG=$(Join-Path $Home_ 'runner.log')`""
        'rem The log of a start is added to the last, until it is 10 MB: then it is kept as runner.log.1 and begun anew.'
        'for %%F in ("%LOG%") do if %%~zF GTR 10485760 move /y "%LOG%" "%LOG%.1" >nul'
        "`"$RunnerExe`" run >> `"%LOG%`" 2>&1"
    ) -join "`r`n"
    if (-not (Test-Path $runCmd) -or ((Get-Content -Raw $runCmd).TrimEnd() -ne $run)) {
        Set-Content -Encoding ASCII -Path $runCmd -Value $run
        $script:Changed = $true
    }
    # The task names its account in the language of this Windows; only the id is the same everywhere.
    function IsSystem($account) {
        if ($account -eq 'S-1-5-18') { return $true }
        try { (New-Object Security.Principal.NTAccount($account)).Translate([Security.Principal.SecurityIdentifier]).Value -eq 'S-1-5-18' }
        catch { $false }
    }
    # A task of this name that runs something else, as one from an older set-up would, is not this installer's task.
    $execute = Join-Path $env:SystemRoot 'System32\cmd.exe'
    $argument = "/c `"`"$runCmd`"`""
    $has = Get-ScheduledTask -TaskName $Task -ErrorAction SilentlyContinue
    $same = $has -and @($has.Actions).Count -eq 1 -and $has.Actions[0].Execute -eq $execute -and
        $has.Actions[0].Arguments -eq $argument -and (IsSystem $has.Principal.UserId)
    if (-not $same) {
        if ($has) { Stop-ScheduledTask -TaskName $Task -ErrorAction SilentlyContinue }
        $action = New-ScheduledTaskAction -Execute $execute -Argument $argument
        $trigger = New-ScheduledTaskTrigger -AtStartup
        $principal = New-ScheduledTaskPrincipal -UserId 'S-1-5-18' -LogonType ServiceAccount -RunLevel Highest
        $settings = New-ScheduledTaskSettingsSet -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) `
            -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
        Register-ScheduledTask -Force -TaskName $Task -Action $action -Trigger $trigger -Principal $principal -Settings $settings | Out-Null
        $script:Changed = $true
    }
    if (-not (SignedIn)) {
        Write-Output 'not started: the runner is not signed in yet'
    }
    elseif ($script:Changed -or (Get-ScheduledTask -TaskName $Task).State -ne 'Running') {
        # Started again only when something of it changed: a start ends the turns that are running.
        Stop-ScheduledTask -TaskName $Task -ErrorAction SilentlyContinue
        Start-ScheduledTask -TaskName $Task
        # A runner that cannot start says so and stops within a second, which leaves the task ready, not running.
        Start-Sleep -Seconds 3
        if ((Get-ScheduledTask -TaskName $Task).State -ne 'Running') {
            Die "the task did not stay running (result $((Get-ScheduledTaskInfo -TaskName $Task).LastTaskResult)); see $(Join-Path $Home_ 'runner.log')"
        }
        Write-Output 'started'
    }
    else {
        Write-Output 'already running'
    }

    Step 'Done'
    Write-Output "runner       $(& $RunnerExe --version)"
    Write-Output "node         $(& (Join-Path $NodeDir 'node.exe') --version)"
    Write-Output "changed      $(if ($script:Changed) { 'yes' } else { 'nothing: the machine was already as this installer leaves it' })"
}
finally {
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $work
}
