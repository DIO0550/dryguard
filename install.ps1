# Install dryguard on Windows x64 using PowerShell 7 or later.
#Requires -Version 7.0
[CmdletBinding()]
param(
    [ValidatePattern('\A(?-i:v)[0-9]+\.[0-9]+\.[0-9]+\z')]
    [string] $Version,

    [ValidateNotNullOrEmpty()]
    [string] $BinDir = (Join-Path $HOME '.local/bin'),

    [ValidateNotNullOrEmpty()]
    [string] $ReleaseDir
)

$ErrorActionPreference = 'Stop'
if (-not $IsWindows -or [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'This installer requires Windows x64.'
}

$route = if ($Version) { "download/$Version" } else { 'latest/download' }
$archive = 'dryguard-x86_64-pc-windows-msvc.zip'
$directory = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($BinDir)
[void][IO.Directory]::CreateDirectory($directory)
$dest = Join-Path $directory 'dryguard.exe'
$existing = Get-Item -LiteralPath $dest -Force -ErrorAction SilentlyContinue
if ($existing -and ($existing.PSIsContainer -or ($existing.Attributes -band [IO.FileAttributes]::ReparsePoint))) {
    throw "Refusing to replace $dest"
}

$stage = Join-Path $directory ([IO.Path]::GetRandomFileName())
[void][IO.Directory]::CreateDirectory($stage)
try {
    foreach ($name in @($archive, "$archive.sha256")) {
        $path = Join-Path $stage $name
        if ($ReleaseDir) {
            Copy-Item -LiteralPath (Join-Path $ReleaseDir $route $name) -Destination $path
            continue
        }
        $url = "https://github.com/DIO0550/dryguard/releases/$route/$name"
        Invoke-WebRequest -Uri $url -OutFile $path -TimeoutSec 180
    }

    $zip = Join-Path $stage $archive
    $digest = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    $checksum = [IO.File]::ReadAllText("$zip.sha256")
    if ($checksum -cne "$digest  $archive`n") {
        throw "SHA-256 verification failed for $archive"
    }

    $binary = Join-Path $stage 'dryguard.exe'
    $package = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        $entries = @($package.Entries | Where-Object { $_.FullName -ceq 'dryguard.exe' })
        if ($entries.Count -ne 1 -or $entries[0].Length -eq 0) {
            throw 'Expected one nonempty dryguard.exe'
        }
        $kind = ($entries[0].ExternalAttributes -shr 16) -band 0xF000
        if ($kind -notin @(0, 0x8000)) {
            throw 'Expected a regular dryguard.exe'
        }
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entries[0], $binary)
    } finally {
        $package.Dispose()
    }
    [IO.File]::Move($binary, $dest, $true)
    Write-Output "Installed $dest"
    Write-Output "Add $directory to PATH to run dryguard."
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force
}
