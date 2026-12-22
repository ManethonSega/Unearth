# Run only on an isolated Windows CI runner. Never select host disks by number.
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'Storage fixtures require an isolated GitHub-hosted runner'
}
$exe = (Resolve-Path 'target\debug\unearth.exe').Path
$build = cargo test --locked --lib --no-run --message-format=json
if ($LASTEXITCODE) { throw 'Cannot build native crash tests' }
$tests = @($build | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object { $_.executable -and $_.profile.test } | ForEach-Object executable)
if ($tests.Count -ne 1) { throw 'Expected a single library test binary' }
$work = Join-Path $env:RUNNER_TEMP ("ue-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $work | Out-Null
function Test-Image([string]$root, [string]$kind) {
    $source = Join-Path $root "input-$kind.img"
    $image = Join-Path $root "copy-$kind.img"
    $map = "$image.map"
    $data = [byte[]]::new(1048576)
    [Random]::new(541).NextBytes($data)
    [IO.File]::WriteAllBytes($source, $data)
    $hash = (Get-FileHash $source).Hash
    & $exe image $source $image --map $map
    if ($LASTEXITCODE -or !(Get-Content $map -First 1).Contains('map v3')) { throw "$kind v3 creation" }
    & $exe image $source $image --map $map --resume
    if ($LASTEXITCODE -or (Get-FileHash $image).Hash -ne $hash) { throw "$kind resume" }
    $saved = (Get-FileHash $map).Hash
    $data[1] = $data[1] -bxor 1
    [IO.File]::WriteAllBytes($image, $data)
    $changed = (Get-FileHash $image).Hash
    & $exe image $source $image --map $map --resume
    if (!$LASTEXITCODE -or (Get-FileHash $image).Hash -ne $changed -or
        (Get-FileHash $map).Hash -ne $saved -or (Get-FileHash $source).Hash -ne $hash) {
        throw "$kind unsafe tamper handling"
    }
    Write-Host "PASS $kind verified v3 copy, resume and tamper refusal"
    $oldTemp = $env:TEMP
    $oldTmp = $env:TMP
    try {
        $env:TEMP = $root
        $env:TMP = $root
        $checks = & ($tests[0]) --exact image::checkpoint::tests::v2_rejects_same_stamp_changes_to_data_holes_and_tail image::checkpoint::tests::abrupt_copy_before_and_after_periodic_checkpoint image::checkpoint::tests::v2_unchanged_resume_and_stale_v2_rejection
        $checks | Write-Host
        if ($LASTEXITCODE -or !($checks -match 'test result: ok. 3 passed')) { throw "$kind crash or V2 failure" }
        Write-Host "PASS $kind crash recovery and v2 compatibility"
    } finally {
        $env:TEMP = $oldTemp
        $env:TMP = $oldTmp
    }
}
function Get-FixtureDisk([string]$path, [long]$size) {
    $disk = @(Get-DiskImage -ImagePath $path | Get-Disk)
    if ($disk.Count -ne 1 -or $disk[0].BusType -ne 'File Backed Virtual' -or
        $disk[0].Size -ne $size -or $disk[0].IsBoot -or $disk[0].IsSystem) {
        throw 'Not our disposable VHDX'
    }
    return $disk[0]
}
function Test-Fixture([string]$kind) {
    $path = Join-Path $work "$kind.vhdx"
    $mb = if ($kind -eq 'ReFS') { 16384 } else { 384 }
    $script = Join-Path $work 'create.txt'
    "create vdisk file=""$path"" maximum=$mb type=expandable" | Set-Content $script -Encoding ascii
    diskpart.exe /s $script
    if ($LASTEXITCODE -or !(Test-Path $path)) { throw "Cannot create $kind fixture" }
    try {
        Mount-DiskImage -ImagePath $path -NoDriveLetter | Out-Null
        $disk = Get-FixtureDisk $path ($mb * 1MB)
        if ($disk.PartitionStyle -ne 'RAW') { throw 'Expected a blank new virtual disk' }
        $part = $disk | Initialize-Disk -PartitionStyle GPT -PassThru |
            New-Partition -UseMaximumSize -AssignDriveLetter
        $vol = $part | Format-Volume -FileSystem $kind -Confirm:$false
        if (!$vol.DriveLetter -or $vol.FileSystem -ne $kind) { throw "Wrong test volume $kind" }
        Test-Image "$($vol.DriveLetter):\" $kind
        if ($kind -eq 'exFAT') {
            $dest = Join-Path $work 'disk.img'
            $map = "$dest.map"
            & $exe image "\\.\PhysicalDrive$($disk.Number)" $dest --map $map --guarded-device --end 8388608
            if (!$LASTEXITCODE -or (Test-Path $dest) -or (Test-Path $map)) { throw 'Writable disk accepted' }
            Dismount-DiskImage -ImagePath $path
            Mount-DiskImage -ImagePath $path -NoDriveLetter -Access ReadOnly | Out-Null
            $disk = Get-FixtureDisk $path ($mb * 1MB)
            if (!$disk.IsReadOnly) { throw 'Read-only fixture required' }
            $raw = "\\.\PhysicalDrive$($disk.Number)"
            $bytes = [byte[]]::new(8388608)
            $file = [IO.File]::Open($raw, 'Open', 'Read', 'ReadWrite')
            try { $file.ReadExactly($bytes) } finally { $file.Dispose() }
            $expected = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes))
            & $exe image $raw $dest --map $map --guarded-device --end 8388608
            if ($LASTEXITCODE -or (Get-FileHash $dest).Hash -ne $expected) { throw 'Disk copy failed' }
            & $exe image $raw $dest --map $map --guarded-device --end 8388608 --resume
            if ($LASTEXITCODE -or (Get-FileHash $dest).Hash -ne $expected) { throw 'Disk resume failed' }
            Write-Host 'PASS guarded read-only disk, independent hash and writable refusal'
        }
    } finally {
        if ((Get-DiskImage -ImagePath $path).Attached) { Dismount-DiskImage -ImagePath $path }
    }
}
try {
    $failed = @()
    foreach ($kind in 'exFAT','FAT32','ReFS','SMB') {
        try {
            if ($kind -eq 'SMB') {
                $unc = '\\localhost\' + $work[0] + '$' + $work.Substring(2)
                Test-Image $unc $kind
            } else { Test-Fixture $kind }
        } catch {
            Write-Host "$kind failed at $($_.InvocationInfo.ScriptLineNumber) with $_"
            $failed += $kind
        }
    }
    if ($failed) { throw "Storage failures $failed" }
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force
}
exit 0
