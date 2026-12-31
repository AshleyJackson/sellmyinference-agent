param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\SmiAgent')
)

$ErrorActionPreference = 'Stop'
$asset = 'smi-agent-windows-x86_64.exe'
$base = 'https://github.com/AshleyJackson/sellmyinference-agent/releases/latest/download'

if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64' -and $env:PROCESSOR_ARCHITEW6432 -ne 'AMD64') {
    throw 'smi-agent releases currently support Windows x86_64 only.'
}
if ([string]::IsNullOrWhiteSpace($InstallDir)) {
    throw 'Set InstallDir or make sure LOCALAPPDATA is available.'
}
$InstallDir = [IO.Path]::GetFullPath($InstallDir)
if ($PSVersionTable.PSVersion.Major -lt 6) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
}

$tempDir = Join-Path ([IO.Path]::GetTempPath()) ("smi-agent-install-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tempDir | Out-Null
try {
    $manifestPath = Join-Path $tempDir 'SHA256SUMS'
    $assetPath = Join-Path $tempDir $asset
    Invoke-WebRequest -UseBasicParsing -Uri "$base/SHA256SUMS" -OutFile $manifestPath
    Invoke-WebRequest -UseBasicParsing -Uri "$base/$asset" -OutFile $assetPath

    $pattern = '^\s*(?<hash>[A-Fa-f0-9]{64})\s+\*?' + [regex]::Escape($asset) + '\s*$'
    $checksums = @()
    foreach ($line in Get-Content -LiteralPath $manifestPath) {
        if ($line -match $pattern) {
            $checksums += $Matches['hash'].ToLowerInvariant()
        }
    }
    if ($checksums.Count -ne 1) {
        throw "The release checksum file has no unique entry for $asset."
    }

    $actual = (Get-FileHash -LiteralPath $assetPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $checksums[0]) {
        throw 'The downloaded binary failed SHA-256 verification.'
    }

    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    $destination = Join-Path $InstallDir 'smi-agent.exe'
    $staged = Join-Path $InstallDir (".smi-agent-install-$PID.exe")
    Copy-Item -LiteralPath $assetPath -Destination $staged -Force
    Move-Item -LiteralPath $staged -Destination $destination -Force

    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $pathEntries = @($userPath -split ';' | Where-Object { $_ })
    if (-not ($pathEntries | Where-Object { $_.TrimEnd('\') -ieq $InstallDir.TrimEnd('\') })) {
        $newPath = (@($pathEntries) + $InstallDir) -join ';'
        [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
        $env:Path = "$env:Path;$InstallDir"
    }
    Write-Host "Installed smi-agent to $destination"
    Write-Host 'Run smi-agent install in an elevated terminal as the same user to configure and enable the worker at boot.'
    Write-Host 'Open a new terminal if smi-agent is not yet on PATH.'
}
finally {
    Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
}
