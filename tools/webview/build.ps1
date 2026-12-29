param([ValidateSet('debug','release')][string]$Profile='debug',[ValidateSet('x64','arm64')][string]$Arch='x64')
$ErrorActionPreference='Stop'
$target=Join-Path $PSScriptRoot '..\..\target'
$out=Join-Path $target "$Profile\webview"
New-Item -ItemType Directory -Force -Path $out | Out-Null
$pkg=Join-Path $target 'webview2-sdk.zip'
if (!(Test-Path -LiteralPath $pkg)) {
    Invoke-WebRequest -UseBasicParsing -Uri 'https://api.nuget.org/v3-flatcontainer/microsoft.web.webview2/1.0.2903.40/microsoft.web.webview2.1.0.2903.40.nupkg' -OutFile $pkg
}
if ((Get-FileHash -LiteralPath $pkg).Hash -ne 'ef128016dd1e51c59178c827ed5b8aa3322c57afa8675d930f8109505542ad74') {throw 'WebView2 SDK checksum mismatch'}
Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive=[IO.Compression.ZipFile]::OpenRead($pkg)
try {
    foreach ($name in @("build/native/$Arch/WebView2Loader.dll",'lib/net462/Microsoft.Web.WebView2.Core.dll','lib/net462/Microsoft.Web.WebView2.WinForms.dll','LICENSE.txt')) {
        $file=$archive.GetEntry($name)
        if ($null -ne $file) {[IO.Compression.ZipFileExtensions]::ExtractToFile($file,(Join-Path $out $file.Name),$true)}
    }
} finally {$archive.Dispose()}
$compiler=Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
& $compiler /nologo /target:winexe /optimize+ /platform:anycpu "/out:$out\DeskGlaze.Web.exe" "/reference:$out\Microsoft.Web.WebView2.Core.dll" "/reference:$out\Microsoft.Web.WebView2.WinForms.dll" (Join-Path $PSScriptRoot 'Window.cs')
if($LASTEXITCODE -ne 0){throw 'C# build failed'}
