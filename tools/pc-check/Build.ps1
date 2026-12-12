# Run from a Visual Studio x64 Developer PowerShell. No redistributable or CRT needed.
$ErrorActionPreference = "Stop"
Push-Location $PSScriptRoot
try {
    clang-cl.exe /nologo /c /W4 /WX /GS- /Zl /clang:-Oz /clang:-ffreestanding /Fo:window.obj window.c
    if ($LASTEXITCODE) { throw "Falha compilando window.c" }
    link.exe /nologo /nodefaultlib /subsystem:windows /entry:pc_check_entry /Brepro /out:../../assets/pc-check-x64.exe window.obj kernel32.lib user32.lib d3d11.lib
    if ($LASTEXITCODE) { throw "Falha vinculando o teste de vídeo" }
} finally {
    Remove-Item window.obj -ErrorAction SilentlyContinue
    Pop-Location
}
