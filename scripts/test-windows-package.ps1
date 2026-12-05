#Requires -Version 7.0
param(
    [Parameter(Mandatory)]
    [string] $Archive,
    [Parameter(Mandatory)]
    [string] $WorkDirectory
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$source = (Resolve-Path -LiteralPath $Archive).ProviderPath
$parent = (Resolve-Path -LiteralPath $WorkDirectory).ProviderPath
$stage = Join-Path $parent ('package-test-' + [guid]::NewGuid().ToString('N'))
$unpacked = Join-Path $stage 'unpacked'
$installed = Join-Path $stage 'installed'
$null = New-Item -ItemType Directory -Path $unpacked
$files = @(
    'AgentDesk.exe', 'agentdesk-host.exe', 'agentdesk-client.exe', 'agentdesk-relay.txt',
    'LICENSE', 'NOTICE', 'README.md',
    'Install-AgentDesk.ps1', 'Uninstall-AgentDesk.ps1', 'BUILD.json', 'SHA256SUMS'
)
$ownedStageFiles = @('host-test.jsonl', 'client-test.jsonl')

function Remove-KnownTree([string] $path, [string[]] $names) {
    if (Test-Path -LiteralPath $path -PathType Container) {
        foreach ($name in $names) {
            $file = Join-Path $path $name
            if (Test-Path -LiteralPath $file -PathType Leaf) { Remove-Item -LiteralPath $file }
        }
        [IO.Directory]::Delete($path, $false)
    }
}

try {
    $zip = [IO.Compression.ZipFile]::OpenRead($source)
    try {
        $entryNames = @($zip.Entries | ForEach-Object FullName)
        if ($entryNames.Count -ne $files.Count -or (Compare-Object $files $entryNames -CaseSensitive)) {
            throw 'The archive contents differ from the AgentDesk package layout.'
        }
        foreach ($name in $files) {
            $entry = $zip.GetEntry($name)
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $unpacked $name), $false)
        }
    } finally {
        $zip.Dispose()
    }

    # Execute only this checkout's release binaries and installer scripts.
    $trusted = [ordered]@{
        'AgentDesk.exe' = Join-Path $root 'target/release/agentdesk-app.exe'
        'agentdesk-host.exe' = Join-Path $root 'target/release/agentdesk-host.exe'
        'agentdesk-client.exe' = Join-Path $root 'target/release/agentdesk-client.exe'
        'Install-AgentDesk.ps1' = Join-Path $root 'scripts/install-windows.ps1'
        'Uninstall-AgentDesk.ps1' = Join-Path $root 'scripts/uninstall-windows.ps1'
    }
    foreach ($file in $trusted.GetEnumerator()) {
        $reference = (Get-FileHash -LiteralPath $file.Value -Algorithm SHA256).Hash
        $actual = (Get-FileHash -LiteralPath (Join-Path $unpacked $file.Key) -Algorithm SHA256).Hash
        if ($actual -cne $reference) { throw "$($file.Key) is not the artifact from this checkout." }
    }

    & (Join-Path $unpacked 'Install-AgentDesk.ps1') -Destination $installed | Out-Null
    $notice = Get-Content -LiteralPath (Join-Path $installed 'NOTICE') -Raw
    if ($notice -notmatch 'work of the Independent JPEG Group' -or $notice -notmatch 'webpki-roots.+CDLA-Permissive-2\.0') {
        throw 'The installed dependency notices are incomplete.'
    }
    foreach ($name in $files) {
        if (-not (Test-Path -LiteralPath (Join-Path $installed $name) -PathType Leaf)) {
            throw "$name is missing after installation."
        }
    }
    $hostExe = Join-Path $installed 'agentdesk-host.exe'
    $hostLog = Join-Path $stage 'host-test.jsonl'
    $card = & $hostExe --probe --audit-log $hostLog
    if ($LASTEXITCODE -ne 0 -or $card[0] -notmatch '^shell:') {
        throw 'The installed host did not produce a Windows diagnostic card.'
    }
    $report = & $hostExe --verify-log $hostLog | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or $report.entries -ne 2 -or $report.unknown_outcome.Count -ne 0) {
        throw 'The installed host did not produce a complete, verifiable audit record.'
    }

    $start = [Diagnostics.ProcessStartInfo]::new((Join-Path $installed 'agentdesk-client.exe'))
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.ArgumentList.Add('--audit-log')
    $start.ArgumentList.Add((Join-Path $stage 'client-test.jsonl'))
    $client = [Diagnostics.Process]::Start($start)
    try {
        $client.StandardInput.AutoFlush = $true
        $client.StandardInput.WriteLine('{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"agentdesk-package-test","version":"0.1.0"}}}')
        $initialize = $client.StandardOutput.ReadLineAsync().WaitAsync([TimeSpan]::FromSeconds(20)).GetAwaiter().GetResult() | ConvertFrom-Json
        if ($initialize.id -ne 1 -or -not $initialize.result.protocolVersion) {
            throw 'The installed MCP client did not negotiate a protocol version.'
        }
        $client.StandardInput.WriteLine('{"jsonrpc":"2.0","method":"notifications/initialized"}')
        $client.StandardInput.WriteLine('{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}')
        $tools = $client.StandardOutput.ReadLineAsync().WaitAsync([TimeSpan]::FromSeconds(20)).GetAwaiter().GetResult() | ConvertFrom-Json
        $names = @($tools.result.tools | ForEach-Object name)
        if ($tools.id -ne 2 -or (Compare-Object @('connect', 'disconnect', 'list_machines', 'probe') $names)) {
            throw 'The installed MCP client exposed an unexpected tool set.'
        }
    } finally {
        $client.StandardInput.Close()
        if (-not $client.WaitForExit(5000)) { $client.Kill($true) }
        $client.WaitForExit()
        $client.Dispose()
    }

    $marker = Join-Path $installed 'unrelated.txt'
    Set-Content -LiteralPath $marker -Value 'preserve this file' -Encoding utf8
    & (Join-Path $installed 'Uninstall-AgentDesk.ps1') -Confirm:$false
    if (-not (Test-Path -LiteralPath $marker -PathType Leaf) -or (Test-Path -LiteralPath $hostExe)) {
        throw 'Uninstall did not preserve the unrelated file and remove the host.'
    }
    Write-Output 'Package checksums, isolated installation, host diagnostic, MCP tools, and uninstall passed.'
} finally {
    Remove-KnownTree $installed ($files + '.agentdesk-install.json' + 'unrelated.txt')
    Remove-KnownTree $unpacked $files
    Remove-KnownTree $stage $ownedStageFiles
}
