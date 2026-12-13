[CmdletBinding()]
param(
    [string]$Executable = 'target/release/bytebroom.exe',
    [string]$Destination = 'target/ByteBroom-Windows-x64.zip'
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

function Resolve-ProjectPath([string]$FilePath) {
    if ([IO.Path]::IsPathRooted($FilePath)) { return $FilePath }
    return Join-Path $root $FilePath
}

$binary = Get-Item -LiteralPath (Resolve-ProjectPath $Executable)
if ($binary.Name -ne 'bytebroom.exe') {
    throw 'Provide the built bytebroom.exe.'
}
$archive = Resolve-ProjectPath $Destination
if ([IO.Path]::GetExtension($archive) -ne '.zip') {
    throw 'The portable package destination must end with .zip.'
}
if (Test-Path -LiteralPath $archive) {
    throw "The archive already exists at $archive. Choose a new destination."
}
[IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($archive)) | Out-Null
$files = @(
    $binary.FullName
    (Join-Path $root 'README.md')
    (Join-Path $root 'docs')
)
$license = Join-Path $root 'LICENSE'
if (Test-Path -LiteralPath $license -PathType Leaf) { $files += $license }
Compress-Archive -LiteralPath $files -DestinationPath $archive
Get-FileHash -LiteralPath $archive -Algorithm SHA256

