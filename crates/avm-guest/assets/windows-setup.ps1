# SPDX-License-Identifier: Apache-2.0
#
# A-VM Windows template first-logon setup.
#
# Runs once (FirstLogonCommands) inside a freshly installed Windows guest:
# enables the OpenSSH server with key-only authentication for the A-VM admin
# account (offline from the Win32-OpenSSH MSI on the setup volume when A-VM
# put it there, else from Windows Update), precompiles the .NET Framework's native images (PowerShell starts
# fast), reports the SSH host key and the result on COM1, removes the
# unattend files (they contain the account password) and shuts down.
#
# Placeholders in double curly braces are replaced by A-VM with validated values.

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Send-Com1([string]$Message) {
    try {
        $port = New-Object System.IO.Ports.SerialPort 'COM1', 115200
        $port.Open()
        $port.WriteLine($Message)
        $port.Close()
    } catch {
        # The serial port is diagnostic only.
    }
}

Start-Transcript -Path 'C:\avm-setup.log' -Force | Out-Null
try {
    Send-Com1 'avm-setup: start'

    $cap = Get-WindowsCapability -Online -Name 'OpenSSH.Server*' | Select-Object -First 1
    $msi = Join-Path $PSScriptRoot 'openssh.msi'
    if ($null -ne $cap -and $cap.State -eq 'Installed') {
        Send-Com1 "avm-setup: $($cap.Name) already installed"
    } elseif (Test-Path -LiteralPath $msi) {
        # Win32-OpenSSH, pinned and verified by A-VM on the host: no
        # Windows Update access needed.
        Send-Com1 'avm-setup: installing OpenSSH Server from openssh.msi (offline)'
        $log = 'C:\avm-openssh-msi.log'
        $p = Start-Process -FilePath 'msiexec.exe' -Wait -PassThru -ArgumentList @(
            '/i', "`"$msi`"", 'ADDLOCAL=Server', '/qn', '/norestart', '/l*v', $log)
        if ($p.ExitCode -ne 0 -and $p.ExitCode -ne 3010) {
            throw "msiexec (openssh.msi) failed with exit code $($p.ExitCode), log $log"
        }
        if ($null -eq (Get-Service -Name sshd -ErrorAction SilentlyContinue)) {
            throw 'openssh.msi installed, but there is no sshd service'
        }
    } else {
        if ($null -eq $cap) { throw 'OpenSSH.Server capability not found' }
        # From Windows Update: needs guest internet access, and can wait
        # behind other servicing. Bounded so the build ends with a reason.
        Send-Com1 "avm-setup: installing $($cap.Name) from Windows Update"
        $job = Start-Job -ScriptBlock {
            param($name)
            Add-WindowsCapability -Online -Name $name | Out-Null
        } -ArgumentList $cap.Name
        if (-not (Wait-Job -Job $job -Timeout 2700)) {
            Stop-Job -Job $job
            throw ("OpenSSH.Server did not install from Windows Update within 45 min " +
                '(no internet in the guest, or Windows Update is busy); run ' +
                'scripts/fetch-openssh-windows.sh on the host to install it offline')
        }
        Receive-Job -Job $job -ErrorAction Stop | Out-Null
    }

    $sshDir = Join-Path $env:ProgramData 'ssh'
    New-Item -ItemType Directory -Force -Path $sshDir | Out-Null

    # Key-only authentication; password login over SSH is disabled.
    Start-Service sshd
    Stop-Service sshd
    $config = Join-Path $sshDir 'sshd_config'
    $lines = Get-Content $config | Where-Object { $_ -notmatch '^\s*PasswordAuthentication\s' }
    Set-Content -Path $config -Value (@('PasswordAuthentication no') + $lines) -Encoding ascii

    # Members of Administrators authenticate with this file (Windows OpenSSH).
    $keys = Join-Path $sshDir 'administrators_authorized_keys'
    Set-Content -Path $keys -Value '{{AUTHORIZED_KEY}}' -Encoding ascii
    icacls.exe $keys /inheritance:r /grant '*S-1-5-32-544:F' /grant '*S-1-5-18:F' | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "icacls failed with $LASTEXITCODE" }

    Set-Service -Name sshd -StartupType Automatic
    Start-Service sshd

    # The rule shipped with OpenSSH.Server only covers the Private profile;
    # QEMU user-mode networking is classified as an unidentified (Public)
    # network, so inbound SSH would be dropped.
    if (Get-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -ErrorAction SilentlyContinue) {
        Set-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -Profile Any -Enabled True
    } else {
        New-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -DisplayName 'OpenSSH Server (sshd)' `
            -Profile Any -Enabled True -Direction Inbound -Protocol TCP -Action Allow -LocalPort 22 | Out-Null
    }
    $rule = Get-NetFirewallRule -Name 'OpenSSH-Server-In-TCP'
    Send-Com1 "avm-setup: firewall rule profile=$($rule.Profile) enabled=$($rule.Enabled)"

    # Reproducible, quickly stoppable test template: the ACPI power button
    # shuts down, no hibernation/Fast Startup, and no automatic Windows
    # Update (it downloads and installs at shutdown, which made runs slow and
    # non-deterministic). Test VMs are disposable and NAT-only. The answer
    # file already sets the policy in the specialize pass, so background
    # updates do not slow down the OpenSSH download above; this repeats it
    # for answer files built without that step.
    powercfg.exe /hibernate off
    powercfg.exe /setacvalueindex SCHEME_CURRENT SUB_BUTTONS PBUTTONACTION 3
    powercfg.exe /setactive SCHEME_CURRENT
    $au = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU'
    New-Item -Path $au -Force | Out-Null
    New-ItemProperty -Path $au -Name 'NoAutoUpdate' -PropertyType DWord -Value 1 -Force | Out-Null

    # Compile the .NET Framework's queued native images now. A fresh install
    # leaves them to an idle-time service, and until then every PowerShell
    # start takes seconds (2.7 s against 0.8 s under WHPX), which A-VM pays
    # on each guest command. Not fatal: only speed depends on it.
    foreach ($fw in 'Framework64', 'Framework') {
        $ngen = Join-Path $env:WINDIR "Microsoft.NET\$fw\v4.0.30319\ngen.exe"
        if (Test-Path -LiteralPath $ngen) {
            $started = Get-Date
            & $ngen executeQueuedItems /nologo | Out-Null
            $took = [int]((Get-Date) - $started).TotalSeconds
            Send-Com1 "avm-setup: ngen $fw exit=$LASTEXITCODE seconds=$took"
        }
    }

    $hostKey = (Get-Content (Join-Path $sshDir 'ssh_host_ed25519_key.pub') -Raw).Trim()
    Send-Com1 "avm-hostkey $hostKey"

    # The answer file asks for one automatic login, for this script. Windows
    # does one more, which every VM from the template would find at its first
    # start: a desktop opens only when somebody logs in.
    $winlogon = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
    Set-ItemProperty -Path $winlogon -Name AutoAdminLogon -Value '0'
    Remove-ItemProperty -Path $winlogon -Name AutoLogonCount, DefaultPassword -ErrorAction SilentlyContinue

    Remove-Item -Force -ErrorAction SilentlyContinue 'C:\Windows\Panther\unattend.xml', `
        'C:\Windows\Panther\Unattend\unattend.xml', 'C:\Windows\System32\Sysprep\unattend.xml'

    Send-Com1 '{{READY_MARKER}}'
} catch {
    Send-Com1 "avm-setup-failed: $($_.Exception.Message)"
} finally {
    Stop-Transcript | Out-Null
}

Stop-Computer -Force
