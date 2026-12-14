#requires -Version 7.0
# Collect the upstream legal files from the exact Windows dependency graph.
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)
$packages = foreach ($target in @('x86_64-pc-windows-msvc','x86_64-unknown-linux-gnu')) {
    $graph = cargo metadata --locked --offline --format-version 1 --filter-platform $target | ConvertFrom-Json -Depth 40
    if ($LASTEXITCODE) { throw "Fetch locked dependencies for $target before collecting notices." }
    $graph.packages
}
$licenses = [ordered]@{}
$document = [Text.StringBuilder]::new()
[void]$document.AppendLine('MKVCraft third-party notices for Windows and Linux x64')
[void]$document.AppendLine('Dependency inventory, including build dependencies. Upstream license choices are shown as declared.')
[void]$document.AppendLine('Firmware catalogue metadata comes from freemkv/marketing at c02e8419874a7dd7061e31745d0fbaa097d636b6. No firmware images are distributed.')
[void]$document.AppendLine('Chat provider presets and streaming adapted from Craft Anything (6135cd20).')
[void]$document.AppendLine([IO.File]::ReadAllText((Join-Path $PSScriptRoot 'craft-anything-MIT.txt')))
foreach ($p in ($packages | Where-Object source | Sort-Object name,version -Unique)) {
    $base = Split-Path $p.manifest_path
    $files = @(Get-ChildItem -LiteralPath $base -File | Where-Object Name -Match '^(license|licence|notice|copying|copyright)([-_.]|$)' | Sort-Object Name)
    if ($p.name -eq 'epaint_default_fonts') {
        $files += @(Get-ChildItem -LiteralPath $base -Filter '*.txt' -File -Recurse | Sort-Object Name)
    }
    [void]$document.AppendLine("$($p.name) $($p.version)  $($p.license)")
    foreach ($file in $files) {
        $text = [IO.File]::ReadAllText($file.FullName).Replace("`r`n","`n").Trim()
        if (!$text) { continue }
        $hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($text)))
        if (!$licenses.Contains($hash)) { $licenses[$hash]=@{ Body=$text; Sources=@() } }
        $licenses[$hash].Sources += "$($p.name) $($p.version) / $($file.Name)"
    }
}
foreach ($entry in $licenses.Values) {
    [void]$document.AppendLine("`n---------------------------------------------------------------")
    [void]$document.AppendLine(($entry.Sources -join "`n"))
    [void]$document.AppendLine("`n"+$entry.Body)
}
[IO.File]::WriteAllText((Join-Path $PWD 'THIRD-PARTY.txt'),$document.ToString(),[Text.UTF8Encoding]::new($false))
