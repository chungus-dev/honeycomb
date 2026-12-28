param([Parameter(Mandatory)][string]$Server)

$ErrorActionPreference = 'Stop'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Tests require a standard user.'
}

$env:HONEYCOMB_TEST_HELPER = Join-Path $PSScriptRoot 'honeycomb-transport.exe'
$env:HONEYCOMB_TEST_CONTENT = Join-Path $PSScriptRoot 'honeycomb-content.exe'
$env:HONEYCOMB_TEST_SERVER = $Server
$env:HONEYCOMB_TEST_CLIPBOARD = [guid]::NewGuid().ToString()
Set-Clipboard -Value $env:HONEYCOMB_TEST_CLIPBOARD

$tests = Get-ChildItem "$PSScriptRoot\tests" -Filter '*.exe' -File
if (!$tests) {
    throw 'Cargo produced no test binaries.'
}

$failed = @()
foreach ($test in $tests) {
    Write-Output "Running $($test.Name)"
    # The runner has no interactive console for a desktop switch.
    & $test.FullName --include-ignored --test-threads=4 --skip session::tests::desktop::interactive::
    if ($LASTEXITCODE) {
        $failed += $test.Name
    }
}
if ($failed) {
    throw "Failed test binaries: $($failed -join ', ')"
}
