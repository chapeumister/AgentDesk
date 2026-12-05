#Requires -Version 7.0
param(
    [Parameter(Mandatory)]
    [string] $OutputZip,
    [string] $RelayUrl = ''
)

$ErrorActionPreference = 'Stop'
if ($RelayUrl) {
    [uri] $relay = $null
    if (-not [uri]::TryCreate($RelayUrl, [UriKind]::Absolute, [ref] $relay) -or
        $relay.Scheme -ne 'wss' -or -not $relay.Host -or $relay.AbsolutePath -ne '/' -or
        $relay.UserInfo -or $relay.Query -or $relay.Fragment) {
        throw 'Provide a WSS relay origin with no credentials, path, query, or fragment.'
    }
}
. (Join-Path $PSScriptRoot 'dependency-notices.ps1')
$root = Split-Path -Parent $PSScriptRoot
$output = [IO.Path]::GetFullPath($OutputZip)
$directory = [IO.Path]::GetDirectoryName($output)
if ([IO.Path]::GetExtension($output) -ne '.zip' -or (Test-Path -LiteralPath $output)) {
    throw 'Choose a new .zip file path.'
}
New-Item -ItemType Directory -Path $directory -Force | Out-Null

$cargo = Get-Command cargo.exe -ErrorAction SilentlyContinue
$cargoPath = if ($cargo) { $cargo.Source } else { Join-Path $env:USERPROFILE '.cargo/bin/cargo.exe' }
if (-not (Test-Path -LiteralPath $cargoPath -PathType Leaf)) {
    throw 'Cargo was not found. Install the Windows MSVC toolchain.'
}

Push-Location $root
try {
    & $cargoPath build --release --locked -p host -p agentdesk-client
    if ($LASTEXITCODE -ne 0) { throw "Release build failed with exit code $LASTEXITCODE." }
    $notice = Get-DependencyNotices $cargoPath $root
    $source = (git rev-parse HEAD).Trim()
    if ($LASTEXITCODE -ne 0) { throw 'Could not identify the source commit.' }
    $modified = @(git status --porcelain --untracked-files=normal)
    if ($LASTEXITCODE -ne 0) { throw 'Could not inspect the source tree.' }
} finally {
    Pop-Location
}

$files = [ordered]@{
    'AgentDesk.exe' = Join-Path $root 'target/release/agentdesk-app.exe'
    'agentdesk-host.exe' = Join-Path $root 'target/release/agentdesk-host.exe'
    'agentdesk-client.exe' = Join-Path $root 'target/release/agentdesk-client.exe'
    'LICENSE' = Join-Path $root 'LICENSE'
    'README.md' = Join-Path $root 'README.md'
    'Install-AgentDesk.ps1' = Join-Path $root 'scripts/install-windows.ps1'
    'Uninstall-AgentDesk.ps1' = Join-Path $root 'scripts/uninstall-windows.ps1'
}
$signatures = [ordered]@{}
foreach ($name in @('AgentDesk.exe', 'agentdesk-host.exe', 'agentdesk-client.exe')) {
    $signatures[$name] = (Get-AuthenticodeSignature -LiteralPath $files[$name]).Status.ToString()
}
$build = [ordered]@{
    product = 'AgentDesk'
    commit = $source
    workingTreeModified = $modified.Count -gt 0
    architecture = [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture.ToString()
    authenticode = $signatures
}

function Add-ZipEntry([IO.Compression.ZipArchive] $archive, [string] $name, [byte[]] $content) {
    $entry = $archive.CreateEntry($name, [IO.Compression.CompressionLevel]::Optimal)
    $stream = $entry.Open()
    try {
        $stream.Write($content)
    } finally {
        $stream.Dispose()
    }
}

$temporary = Join-Path $directory ([IO.Path]::GetFileName($output) + '.' + [guid]::NewGuid().ToString('N') + '.tmp')
$utf8 = [Text.UTF8Encoding]::new($false)
$written = $false
try {
    $stream = [IO.File]::Open($temporary, [IO.FileMode]::CreateNew)
    $written = $true
    try {
        $archive = [IO.Compression.ZipArchive]::new($stream, [IO.Compression.ZipArchiveMode]::Create)
        try {
            $hashes = foreach ($file in $files.GetEnumerator()) {
                $bytes = [IO.File]::ReadAllBytes($file.Value)
                Add-ZipEntry $archive $file.Key $bytes
                $hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant()
                "$hash  $($file.Key)"
            }
            $noticeBytes = $utf8.GetBytes($notice)
            Add-ZipEntry $archive 'NOTICE' $noticeBytes
            $noticeHash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($noticeBytes)).ToLowerInvariant()
            $relayBytes = $utf8.GetBytes($RelayUrl + "`n")
            Add-ZipEntry $archive 'agentdesk-relay.txt' $relayBytes
            $relayHash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($relayBytes)).ToLowerInvariant()
            $buildBytes = $utf8.GetBytes(($build | ConvertTo-Json -Depth 4) + "`n")
            Add-ZipEntry $archive 'BUILD.json' $buildBytes
            $buildHash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($buildBytes)).ToLowerInvariant()
            $manifest = (@($hashes) + "$noticeHash  NOTICE" + "$relayHash  agentdesk-relay.txt" + "$buildHash  BUILD.json") -join "`n"
            Add-ZipEntry $archive 'SHA256SUMS' ($utf8.GetBytes($manifest + "`n"))
        } finally {
            $archive.Dispose()
        }
    } finally {
        $stream.Dispose()
    }
    Move-Item -LiteralPath $temporary -Destination $output
    $written = $false
} finally {
    if ($written -and (Test-Path -LiteralPath $temporary -PathType Leaf)) {
        Remove-Item -LiteralPath $temporary
    }
}

Write-Output $output
