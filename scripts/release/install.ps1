# Install janus from the latest GitHub release (Windows):
#   irm https://github.com/Mearman/janus/releases/latest/download/install.ps1 | iex
# $env:JANUS_VERSION = "v0.1.0" picks a release; $env:JANUS_INSTALL_DIR sets the destination.
$ErrorActionPreference = "Stop"
$repo = "Mearman/janus"
$dir = if ($env:JANUS_INSTALL_DIR) { $env:JANUS_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "janus\bin" }

$arch = (Get-CimInstance Win32_Processor | Select-Object -First 1).Architecture
$target = switch ($arch) {
  9  { "x86_64-pc-windows-msvc" }
  12 { "aarch64-pc-windows-msvc" }
  default { throw "janus: no release for processor architecture $arch" }
}

if ($env:JANUS_VERSION) {
  $tag = $env:JANUS_VERSION
} else {
  [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
  $req = [System.Net.HttpWebRequest]::Create("https://github.com/$repo/releases/latest")
  $req.Method = "HEAD"
  $req.AllowAutoRedirect = $true
  $req.UserAgent = "janus-installer"
  $resp = $req.GetResponse()
  try {
    $tag = ($resp.ResponseUri.AbsolutePath.TrimEnd('/') -split '/')[-1]
  } finally {
    $resp.Close()
  }
  if (-not $tag -or $tag -eq "latest" -or $tag -eq "releases") {
    throw "janus: could not resolve latest release tag"
  }
}
$ver = $tag -replace '^v', ''
$base = "https://github.com/$repo/releases/download/$tag"
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ([System.Guid]::NewGuid())
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
  $stem = "janus-$ver-$target"
  $archive = "$stem.zip"
  try {
    Invoke-WebRequest "$base/$archive" -OutFile (Join-Path $tmp $archive)
  } catch {
    # Releases prior to 0.6.0 published unversioned archive filenames and directory names.
    $stem = "janus-$target"
    $archive = "$stem.zip"
    Invoke-WebRequest "$base/$archive" -OutFile (Join-Path $tmp $archive)
  }
  Invoke-WebRequest "$base/$archive.sha256" -OutFile (Join-Path $tmp "$archive.sha256")
  $expected = ((Get-Content (Join-Path $tmp "$archive.sha256")) -split " ")[0]
  $actual = (Get-FileHash (Join-Path $tmp $archive) -Algorithm SHA256).Hash
  if ($expected -ne $actual) { throw "janus: checksum mismatch for $archive" }
  Expand-Archive (Join-Path $tmp $archive) -DestinationPath $tmp
  New-Item -ItemType Directory -Force -Path $dir | Out-Null
  Copy-Item (Join-Path $tmp "$stem\janus.exe") (Join-Path $dir "janus.exe") -Force
  Write-Host "janus installed to $dir"
  if (($env:PATH -split ";") -notcontains $dir) { Write-Host "add $dir to PATH to run it" }
} finally {
  Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
}
