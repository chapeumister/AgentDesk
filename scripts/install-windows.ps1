#Requires -Version 7.0
param(
    [string] $Destination = (Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'Programs/AgentDesk')
)

$ErrorActionPreference = 'Stop'
$expected = @(
    'AgentDesk.exe', 'agentdesk-host.exe', 'agentdesk-client.exe', 'agentdesk-relay.txt',
    'LICENSE', 'NOTICE', 'README.md',
    'Install-AgentDesk.ps1', 'Uninstall-AgentDesk.ps1', 'BUILD.json'
)
$manifest = Join-Path $PSScriptRoot 'SHA256SUMS'
$hashes = @{}
foreach ($line in [IO.File]::ReadAllLines($manifest)) {
    if ($line -notmatch '^([0-9a-fA-F]{64})  ([A-Za-z0-9_.-]+)$') {
        throw 'The package contains an invalid checksum entry.'
    }
    $name = $Matches[2]
    if ($name -cnotin $expected -or $hashes.ContainsKey($name)) {
        throw "The package contains an unexpected checksum entry for $name."
    }
    $hashes[$name] = $Matches[1]
}
if ($hashes.Count -ne $expected.Count) {
    throw 'The package checksum list is incomplete.'
}

$target = [IO.Path]::GetFullPath($Destination)
$parent = [IO.Path]::GetDirectoryName($target)
if (-not $parent -or (Test-Path -LiteralPath $target)) {
    throw 'Choose a new AgentDesk installation directory.'
}
$parent = (New-Item -ItemType Directory -Path $parent -Force).FullName
$parent = (Resolve-Path -LiteralPath $parent).ProviderPath
$target = Join-Path $parent ([IO.Path]::GetFileName($target))
$staging = Join-Path $parent ('.AgentDesk-' + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $staging
$files = @($expected) + 'SHA256SUMS' + '.agentdesk-install.json'
$installed = $false
try {
    foreach ($name in $expected) {
        $source = Join-Path $PSScriptRoot $name
        $copy = Join-Path $staging $name
        Copy-Item -LiteralPath $source -Destination $copy
        $hash = (Get-FileHash -LiteralPath $copy -Algorithm SHA256).Hash
        if ($hash -ine $hashes[$name]) {
            throw "Checksum mismatch for $name."
        }
    }
    Copy-Item -LiteralPath $manifest -Destination (Join-Path $staging 'SHA256SUMS')
    $record = @{ product = 'AgentDesk'; destination = $target; installer = 1 }
    $record | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $staging '.agentdesk-install.json') -Encoding utf8
    $resolvedStaging = (Resolve-Path -LiteralPath $staging).ProviderPath
    if ($resolvedStaging -ine $staging -or [IO.Path]::GetDirectoryName($resolvedStaging) -ine $parent) {
        throw 'The temporary installation directory resolved outside its parent.'
    }
    [IO.Directory]::Move($resolvedStaging, $target)
    $installed = $true
} finally {
    if (-not $installed -and (Test-Path -LiteralPath $staging -PathType Container)) {
        foreach ($name in $files) {
            $path = Join-Path $staging $name
            if (Test-Path -LiteralPath $path -PathType Leaf) {
                Remove-Item -LiteralPath $path
            }
        }
        [IO.Directory]::Delete($staging, $false)
    }
}
Write-Output $target
