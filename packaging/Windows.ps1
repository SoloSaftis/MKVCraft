#requires -Version 7.0
# Build two ordinary MSI packages from a locked, remapped release build.
# No custom actions, driver installation, network calls or changes to user settings.
[CmdletBinding()]
param([switch]$SkipBuild, [switch]$OfflinePack)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = Split-Path $PSScriptRoot -Parent
Set-Location -LiteralPath $root
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(\d+\.\d+\.\d+)"').Matches[0].Groups[1].Value
if ($SkipBuild -and $OfflinePack) { throw 'Offline packages require a fresh build.' }
if (!$SkipBuild) {
    $env:MKVCRAFT_BUNDLE_FIRMWARE = if ($OfflinePack) { '1' } else { '0' }
    $env:CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$env:USERPROFILE=/user"+[char]31+"--remap-path-prefix=$PWD=/src"
    cargo build --release --locked --features mmbd
    if ($LASTEXITCODE) { throw 'Release build failed' }
}
$exe = Get-Item -LiteralPath target\release\MKVCraft.exe
$expected = if ($OfflinePack) { 'MKVCraft Offline' } else { 'MKVCraft' }
if ($exe.VersionInfo.ProductName -ne $expected -or $exe.VersionInfo.ProductVersion -ne $version) {
    throw 'Unexpected edition or version. Rebuild before packaging.'
}
$check = Start-Process -FilePath $exe.FullName -ArgumentList '--firmware-self-test' -WindowStyle Hidden -Wait -PassThru
if ($check.ExitCode -ne 0) { throw 'Offline firmware diagnostics failed.' }
$destination = if ($OfflinePack) { 'installers\Offline' } else { 'installers' }
$out = (New-Item -ItemType Directory -Force -Path $destination).FullName
$work = (New-Item -ItemType Directory -Path ("target\msi-"+[guid]::NewGuid())).FullName
$installer = New-Object -ComObject WindowsInstaller.Installer
function Invoke-MsiMethod($Object,[string]$Name,[object[]]$Arguments=@()) {
    $Object.GetType().InvokeMember($Name,'InvokeMethod',$null,$Object,$Arguments)
}
function Get-MsiValue($Object,[string]$Name,[object[]]$Arguments=@()) {
    $Object.GetType().InvokeMember($Name,'GetProperty',$null,$Object,$Arguments)
}
function Invoke-MsiSql([string]$Sql,$Record=$null) {
    try {
        $view = Invoke-MsiMethod $db OpenView @($Sql)
        if ($null -eq $Record) { Invoke-MsiMethod $view Execute }
        else { Invoke-MsiMethod $view Execute @($Record) }
        Invoke-MsiMethod $view Close
    } catch { throw "$Sql - $_" }
}
function New-MsiTable([string]$Name,[string]$Fields,[string]$Key) {
    Invoke-MsiSql ("CREATE TABLE [{0}] ({1} PRIMARY KEY {2})" -f $Name,$Fields,$Key).Replace('[',[char]96).Replace(']',[char]96)
}
function Add-MsiRow([string]$Table,[string]$Columns,[string]$Values) {
    $quoted = ($Columns.Split(',') | ForEach-Object { [char]96+$_+[char]96 }) -join ','
    Invoke-MsiSql ("INSERT INTO [{0}] ({1}) VALUES ({2})" -f $Table,$quoted,$Values).Replace("[$Table]",([char]96+$Table+[char]96))
}
function Add-MsiProperty([string]$Key,[string]$Value) {
    Add-MsiRow Property 'Property,Value' "'$Key','$Value'"
}
# Reopen each committed database and compare its embedded file to the tested EXE.
function Test-MsiPayload([string]$Path) {
    $db = Invoke-MsiMethod $installer OpenDatabase @("$Path",0)
    $view = Invoke-MsiMethod $db OpenView @("SELECT Data FROM _Streams WHERE Name='App.cab'")
    Invoke-MsiMethod $view Execute
    $record = Invoke-MsiMethod $view Fetch
    $size = Get-MsiValue $record DataSize @(1)
    if ($size -ne (Get-Item "$work\App.cab").Length) { throw 'Unexpected cabinet size.' }
    $data = $record.GetType().InvokeMember('ReadStream','InvokeMethod',$null,$record,@(1,$size,1))
    $folder = (New-Item -ItemType Directory -Path "$work\$([guid]::NewGuid())").FullName
    $cab = "$folder.cab"
    [IO.File]::WriteAllBytes($cab,[Text.Encoding]::Latin1.GetBytes($data))
    if ((Get-FileHash $cab).Hash -ne (Get-FileHash "$work\App.cab").Hash) { throw 'Damaged cabinet.' }
    expand.exe $cab "$folder\AppExe" | Out-Null
    if ($LASTEXITCODE -or (Get-FileHash "$folder\AppExe").Hash -ne (Get-FileHash $exe.FullName).Hash) {
        throw 'The embedded executable did not pass verification.'
    }
    $view = Invoke-MsiMethod $db OpenView @('SELECT `Data` FROM `Icon` WHERE `Name`=''MKVCraft.ico''')
    Invoke-MsiMethod $view Execute
    $icon = Invoke-MsiMethod $view Fetch
    $length = Get-MsiValue $icon DataSize @(1)
    $bytes = $icon.GetType().InvokeMember('ReadStream','InvokeMethod',$null,$icon,@(1,$length,1))
    $hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::Latin1.GetBytes($bytes)))
    if ($hash -ne (Get-FileHash "$root\packaging\mkvcraft.ico").Hash) { throw 'Installer icon mismatch.' }
    $view = Invoke-MsiMethod $db OpenView @('SELECT `Value` FROM `Property` WHERE `Property`=''ARPPRODUCTICON''')
    Invoke-MsiMethod $view Execute
    if ((Get-MsiValue (Invoke-MsiMethod $view Fetch) StringData @(1)) -ne 'MKVCraft.ico') { throw 'Missing product icon.' }
    $view = Invoke-MsiMethod $db OpenView @('SELECT FileName FROM File')
    Invoke-MsiMethod $view Execute
    $entry = Invoke-MsiMethod $view Fetch
    if ((Get-MsiValue $entry StringData @(1)) -ne 'MKVCraft.exe' -or $null -ne (Invoke-MsiMethod $view Fetch)) {
        throw 'Unexpected installer file list.'
    }
}
function New-WindowsPackage([bool]$Machine) {
    $scope = if ($Machine) {'AllUsers'} else {'CurrentUser'}
    $folder = if ($Machine) {'ProgramFiles64Folder'} else {'LocalAppDataFolder'}
    $upgrade = if ($Machine) {'{EB810BD3-9D5E-4F52-BEB2-7EB4CFA1D7B4}'} else {'{295D6C34-A7FE-4B70-9208-F05742538533}'}
    $component = if ($Machine) {'{60570A02-F1BD-4BE1-A721-51D1FFC70219}'} else {'{131AE997-2D4B-411F-8A62-3113FEC47015}'}
    $filename = "MKVCraft-$version-Windows-x64-$scope.msi"
    $path = "$work\$filename"
    $db = Invoke-MsiMethod $installer OpenDatabase @($path,3)
    $summary = Get-MsiValue $db SummaryInformation @(20)
    $flags = if ($Machine) {2} else {10}
    $props = @{ 1=1252; 2='Installation Database'; 3='MKVCraft'; 4='MKVCraft'; 7='x64;1033'; 9=[guid]::NewGuid().ToString('B').ToUpperInvariant(); 14=500; 15=$flags; 18='MKVCraft Packaging' }
    foreach ($id in $props.Keys) {
        $summary.GetType().InvokeMember('Property','SetProperty',$null,$summary,@($id,$props[$id]))
    }
    Invoke-MsiMethod $summary Persist
    New-MsiTable Property '[Property] CHAR(72) NOT NULL, [Value] CHAR(0) NOT NULL LOCALIZABLE' '[Property]'
    Add-MsiProperty ProductName "MKVCraft ($scope)"
    Add-MsiProperty ProductVersion $version
    Add-MsiProperty ProductCode ([guid]::NewGuid().ToString('B').ToUpperInvariant())
    Add-MsiProperty UpgradeCode $upgrade
    Add-MsiProperty ProductLanguage 1033
    Add-MsiProperty Manufacturer MKVCraft
    Add-MsiProperty ARPNOMODIFY 1
    # The non-advertised Start menu shortcut inherits the executable's icon.
    New-MsiTable Icon '[Name] CHAR(72) NOT NULL, [Data] OBJECT NOT NULL' '[Name]'
    $icon = Invoke-MsiMethod $installer CreateRecord @(1)
    Invoke-MsiMethod $icon SetStream @(1,"$root\packaging\mkvcraft.ico")
    Invoke-MsiSql 'INSERT INTO `Icon` (`Name`,`Data`) VALUES (''MKVCraft.ico'',?)' $icon
    Add-MsiProperty ARPPRODUCTICON 'MKVCraft.ico'
    Add-MsiProperty SecureCustomProperties 'OLDVERSION;NEWERVERSION'
    if ($Machine) { Add-MsiProperty ALLUSERS 1 }
    New-MsiTable Directory '[Directory] CHAR(72) NOT NULL, [Directory_Parent] CHAR(72), [DefaultDir] CHAR(255) NOT NULL LOCALIZABLE' '[Directory]'
    Add-MsiRow Directory 'Directory,DefaultDir' "'TARGETDIR','SourceDir'"
    Add-MsiRow Directory 'Directory,Directory_Parent,DefaultDir' "'$folder','TARGETDIR','.'"
    Add-MsiRow Directory 'Directory,Directory_Parent,DefaultDir' "'INSTALLDIR','$folder','MKVCraft'"
    Add-MsiRow Directory 'Directory,Directory_Parent,DefaultDir' "'ProgramMenuFolder','TARGETDIR','.'"
    New-MsiTable Component '[Component] CHAR(72) NOT NULL, [ComponentId] CHAR(38), [Directory_] CHAR(72) NOT NULL, [Attributes] SHORT NOT NULL, [Condition] CHAR(255), [KeyPath] CHAR(72)' '[Component]'
    Add-MsiRow Component 'Component,ComponentId,Directory_,Attributes,KeyPath' "'Main','$component','INSTALLDIR',256,'AppExe'"
    New-MsiTable Feature '[Feature] CHAR(38) NOT NULL, [Feature_Parent] CHAR(38), [Title] CHAR(64) LOCALIZABLE, [Description] CHAR(255) LOCALIZABLE, [Display] SHORT, [Level] SHORT NOT NULL, [Directory_] CHAR(72), [Attributes] SHORT NOT NULL' '[Feature]'
    Add-MsiRow Feature 'Feature,Title,Display,Level,Directory_,Attributes' "'Application','MKVCraft',1,1,'INSTALLDIR',0"
    New-MsiTable FeatureComponents '[Feature_] CHAR(38) NOT NULL, [Component_] CHAR(72) NOT NULL' '[Feature_], [Component_]'
    Add-MsiRow FeatureComponents 'Feature_,Component_' "'Application','Main'"
    New-MsiTable File '[File] CHAR(72) NOT NULL, [Component_] CHAR(72) NOT NULL, [FileName] CHAR(255) NOT NULL LOCALIZABLE, [FileSize] LONG NOT NULL, [Version] CHAR(72), [Language] CHAR(20), [Attributes] SHORT, [Sequence] SHORT NOT NULL' '[File]'
    Add-MsiRow File 'File,Component_,FileName,FileSize,Attributes,Sequence' "'AppExe','Main','MKVCraft.exe',$($exe.Length),512,1"
    New-MsiTable Media '[DiskId] SHORT NOT NULL, [LastSequence] LONG NOT NULL, [DiskPrompt] CHAR(64) LOCALIZABLE, [Cabinet] CHAR(255), [VolumeLabel] CHAR(32), [Source] CHAR(72)' '[DiskId]'
    Add-MsiRow Media 'DiskId,LastSequence,Cabinet' "1,1,'#App.cab'"
    $stream = Invoke-MsiMethod $installer CreateRecord @(1)
    Invoke-MsiMethod $stream SetStream @(1,"$work\App.cab")
    Invoke-MsiSql 'INSERT INTO `_Streams` (`Name`,`Data`) VALUES (''App.cab'',?)' $stream
    New-MsiTable Shortcut '[Shortcut] CHAR(72) NOT NULL, [Directory_] CHAR(72) NOT NULL, [Name] CHAR(128) NOT NULL LOCALIZABLE, [Component_] CHAR(72) NOT NULL, [Target] CHAR(72) NOT NULL, [Arguments] CHAR(255), [Description] CHAR(255) LOCALIZABLE, [Hotkey] SHORT, [Icon_] CHAR(72), [IconIndex] SHORT, [ShowCmd] SHORT, [WkDir] CHAR(72)' '[Shortcut]'
    Add-MsiRow Shortcut 'Shortcut,Directory_,Name,Component_,Target,WkDir' "'StartMenu','ProgramMenuFolder','MKVCraft','Main','[#AppExe]','INSTALLDIR'"
    New-MsiTable Upgrade '[UpgradeCode] CHAR(38) NOT NULL, [VersionMin] CHAR(20), [VersionMax] CHAR(20), [Language] CHAR(255), [Attributes] LONG NOT NULL, [Remove] CHAR(255), [ActionProperty] CHAR(72) NOT NULL' '[UpgradeCode], [VersionMin], [VersionMax], [Language], [Attributes]'
    Add-MsiRow Upgrade 'UpgradeCode,VersionMin,VersionMax,Attributes,ActionProperty' "'$upgrade','0.0.0','$version',768,'OLDVERSION'"
    Add-MsiRow Upgrade 'UpgradeCode,VersionMin,Attributes,ActionProperty' "'$upgrade','$version',2,'NEWERVERSION'"
    New-MsiTable LaunchCondition '[Condition] CHAR(255) NOT NULL, [Description] CHAR(255) NOT NULL LOCALIZABLE' '[Condition]'
    Add-MsiRow LaunchCondition 'Condition,Description' "'Installed OR (VersionNT64 AND NOT NEWERVERSION)','Requires 64-bit Windows. A newer version must be removed before downgrading.'"
    New-MsiTable InstallExecuteSequence '[Action] CHAR(72) NOT NULL, [Condition] CHAR(255), [Sequence] SHORT' '[Action]'
    $actions = [ordered]@{FindRelatedProducts=25; LaunchConditions=100; CostInitialize=800; FileCost=900; CostFinalize=1000; InstallValidate=1400; InstallInitialize=1500; RemoveExistingProducts=1510; ProcessComponents=1600; UnpublishFeatures=1800; RemoveShortcuts=3200; RemoveFiles=3500; InstallFiles=4000; CreateShortcuts=4500; RegisterUser=6000; RegisterProduct=6100; PublishFeatures=6300; PublishProduct=6400; InstallFinalize=6600}
    foreach ($action in $actions.Keys) {
        Add-MsiRow InstallExecuteSequence 'Action,Sequence' "'$action',$($actions[$action])"
    }
    Invoke-MsiMethod $db Commit
    Write-Output $filename
}
Push-Location -LiteralPath $work
try {
    Copy-Item -LiteralPath $exe.FullName -Destination AppExe
    makecab.exe /D CompressionType=MSZIP AppExe App.cab | Out-Null
    if ($LASTEXITCODE) { throw 'Cabinet creation failed' }
    $files = @(foreach ($machine in @($false,$true)) {
        New-WindowsPackage $machine | Where-Object { $_ -is [string] -and $_ -like 'MKVCraft-*.msi' }
    })
    if ($files.Count -ne 2) { throw 'Expected both Windows packages.' }
} finally { Pop-Location }
[GC]::Collect()
[GC]::WaitForPendingFinalizers()
foreach ($name in $files) {
    Test-MsiPayload "$work\$name"
    Copy-Item -LiteralPath (Join-Path $work $name) -Destination $out
    Write-Host "Built $name"
}
$portable = "MKVCraft-$version-Windows-x64-Portable.zip"
Compress-Archive -LiteralPath $exe.FullName -DestinationPath "$out\$portable" -Force
Expand-Archive -LiteralPath "$out\$portable" -DestinationPath "$work\portable"
if ((Get-FileHash "$work\portable\MKVCraft.exe").Hash -ne (Get-FileHash $exe.FullName).Hash) { throw 'Damaged portable archive.' }
$hashes = foreach ($item in ($files+@($portable))) {
    $hash = (Get-FileHash -LiteralPath (Join-Path $out $item) -Algorithm SHA256).Hash
    "$hash  $item"
}
$hashes | Set-Content -LiteralPath "$out\SHA256SUMS.txt" -Encoding ascii
$hashes | Set-Content -LiteralPath "$out\MKVCraft-$version-Windows-x64-SHA256SUMS.txt" -Encoding ascii
