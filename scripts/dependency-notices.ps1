function Get-DependencyNotices([string] $CargoPath, [string] $Root) {
    $cargoVersion = & $CargoPath --version --verbose
    $hostLine = $cargoVersion | Where-Object { $_ -like 'host: *' } | Select-Object -First 1
    if ($LASTEXITCODE -ne 0 -or -not $hostLine) { throw 'Could not determine the Cargo host target.' }
    $hostTarget = $hostLine.Substring('host: '.Length)
    $metadata = & $CargoPath metadata --locked --format-version 1 --filter-platform $hostTarget | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or -not $metadata.resolve) { throw 'Could not enumerate release dependencies.' }

    $packages = @{}
    foreach ($package in $metadata.packages) { $packages[$package.id] = $package }
    $nodes = @{}
    foreach ($node in $metadata.resolve.nodes) { $nodes[$node.id] = $node }
    $pending = [Collections.Generic.Stack[string]]::new()
    foreach ($id in $metadata.workspace_members) {
        if ($packages[$id].name -in @('host', 'agentdesk-client')) { $pending.Push($id) }
    }
    if ($pending.Count -ne 2) { throw 'Could not identify both AgentDesk release binaries.' }
    $visited = [Collections.Generic.HashSet[string]]::new()
    $dependencies = while ($pending.Count -gt 0) {
        $id = $pending.Pop()
        if (-not $visited.Add($id)) { continue }
        if ($packages[$id].source -like 'registry+*') { $packages[$id] }
        foreach ($dependency in $nodes[$id].deps) {
            if ($dependency.dep_kinds | Where-Object { $null -eq $_.kind }) {
                $pending.Push($dependency.pkg)
            }
        }
    }

    $notice = [Text.StringBuilder]::new()
    $null = $notice.Append([IO.File]::ReadAllText((Join-Path $Root 'NOTICE')).TrimEnd()).Append("`n`n")
    $null = $notice.Append("Windows runtime dependencies`n")
    foreach ($package in ($dependencies | Sort-Object name, version)) {
        $null = $notice.Append("`n$($package.name) $($package.version) [$($package.license)]`n")
        $null = $notice.Append("https://crates.io/crates/$($package.name)/$($package.version)`n")
        $directory = Split-Path -Parent $package.manifest_path
        $licenses = Get-ChildItem -LiteralPath $directory -File |
            Where-Object Name -Match '^(COPYING|LICEN[CS]E|NOTICE)($|[-_.])' |
            Sort-Object Name
        foreach ($file in $licenses) {
            $null = $notice.Append("`n--- $($file.Name) ---`n").Append([IO.File]::ReadAllText($file.FullName).TrimEnd()).Append("`n")
        }
    }
    return $notice.ToString()
}
