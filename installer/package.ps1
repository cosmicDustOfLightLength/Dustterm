# Makes the Windows installers (.exe and .msi) and the portable version (.zip) in `dist`.
# Run after: cargo build --release --locked -p dustterm-desktop
# Needs cargo-about:  cargo install cargo-about --version 0.9.3 --locked --features cli
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$dist = Join-Path $root 'dist'
$work = Join-Path $root 'target\package'

function Run([string] $program, [string[]] $arguments) {
    & $program @arguments
    if ($LASTEXITCODE -ne 0) { throw "$program failed with code $LASTEXITCODE" }
}

$cargo = Get-Content (Join-Path $root 'Cargo.toml') -Raw
if ($cargo -notmatch '(?ms)^\[workspace\.package\]\s*^version = "(\d+\.\d+\.\d+)"') { throw 'No version in Cargo.toml' }
$version = $Matches[1]

Remove-Item $dist, $work -Recurse -Force -ErrorAction SilentlyContinue
$files = Join-Path $work 'files'
New-Item $dist, $files -ItemType Directory -Force | Out-Null

Copy-Item (Join-Path $root 'target\release\dustterm.exe') $files
Copy-Item (Join-Path $root 'LICENSE') (Join-Path $files 'LICENSE.txt')
Copy-Item (Join-Path $root 'README.md'), (Join-Path $root 'THIRD_PARTY_NOTICES.md') $files
Push-Location $root
try {
    Run 'cargo' @('about', 'generate', '--locked', '--workspace', '--output-file',
        (Join-Path $files 'THIRD_PARTY_LICENSES.html'), 'licenses/third-party-dependencies.hbs')
} finally { Pop-Location }

# A tool from nuget.org, checked against a fixed SHA-256.
function Get-Tool([string] $name, [string] $version, [string] $sha256) {
    $package = Join-Path $work "$name.zip"
    Invoke-WebRequest "https://www.nuget.org/api/v2/package/$name/$version" -OutFile $package -UseBasicParsing
    if ((Get-FileHash $package -Algorithm SHA256).Hash -ne $sha256) {
        throw "The downloaded package $name is not the expected one"
    }
    $folder = Join-Path $work $name
    Expand-Archive $package $folder
    $folder
}

$wix = Get-Tool 'wix' '3.14.1' '15D50463C73DCE31FBEA5440AC33AF47E92D54D4188166D207E9E39577B8FE0F'
Run (Join-Path $wix 'tools\candle.exe') @('-nologo', '-arch', 'x64', "-dVersion=$version", "-dRoot=$root",
    "-dFiles=$files", '-out', (Join-Path $work 'dustterm.wixobj'), (Join-Path $PSScriptRoot 'dustterm.wxs'))
Run (Join-Path $wix 'tools\light.exe') @('-nologo', '-spdb', '-out',
    (Join-Path $dist "Dustterm-$version-x64.msi"), (Join-Path $work 'dustterm.wixobj'))

$inno = Get-Tool 'tools.innosetup' '6.7.3' 'F780898E402FF80612CC8D9FCB8C6E02932BD1CB4C900FFDAA31F9341CFB49F4'
Run (Join-Path $inno 'tools\ISCC.exe') @('/Qp', "/DVersion=$version", "/DRoot=$root", "/DFiles=$files",
    "/DOutput=$dist", (Join-Path $PSScriptRoot 'dustterm.iss'))

# Portable: the folder `dustterm-data` next to the program makes it keep its data there.
$portable = Join-Path $work "Dustterm-$version-portable"
Copy-Item $files $portable -Recurse
New-Item (Join-Path $portable 'dustterm-data') -ItemType Directory | Out-Null
Add-Type -AssemblyName System.IO.Compression.FileSystem
[IO.Compression.ZipFile]::CreateFromDirectory($portable, (Join-Path $dist "Dustterm-$version-x64-portable.zip"),
    [IO.Compression.CompressionLevel]::Optimal, $true)

$sums = Get-ChildItem $dist -File | ForEach-Object {
    '{0}  {1}' -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower(), $_.Name
}
[IO.File]::WriteAllText((Join-Path $dist 'SHA256SUMS.txt'), (($sums -join "`n") + "`n"))
Get-ChildItem $dist | Format-Table Name, Length
