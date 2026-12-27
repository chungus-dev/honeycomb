$ErrorActionPreference = 'Stop'
$server = [uri]$env:GITHUB_SERVER_URL
$build = cargo test --workspace --all-targets --release --locked --no-run --message-format=json-render-diagnostics
if ($LASTEXITCODE) {
    exit $LASTEXITCODE
}

$suite = Join-Path $env:ProgramData "Honeycomb-$([guid]::NewGuid())"
$user = $null
$process = $null
$tests = New-Item -ItemType Directory -Path "$suite\tests" -Force
try {
    $build | ConvertFrom-Json |
        Where-Object { $_.profile.test -and $_.executable } |
        ForEach-Object { Copy-Item $_.executable $tests.FullName }
    Copy-Item "$PSScriptRoot\suite.ps1" $suite
    Copy-Item target/release/honeycomb-transport.exe $suite
    Copy-Item target/release/honeycomb-content.exe $suite

    # The hosted runner is an administrator. The sandbox rejects elevated clients.
    $password = ConvertTo-SecureString "Hc!9$([guid]::NewGuid())" -AsPlainText -Force
    $user = New-LocalUser -Name HoneycombTest -Password $password
    Add-LocalGroupMember -SID S-1-5-32-545 -Member $user

    # Leave Environment unset so Windows builds it from the test user's profile.
    $start = [Diagnostics.ProcessStartInfo]::new("$PSHOME\pwsh.exe")
    $start.UserName = $user.Name
    $start.Domain = '.'
    $start.Password = $password
    $start.LoadUserProfile = $true
    $start.WorkingDirectory = $suite
    $start.Arguments = "-NoProfile -NonInteractive -File .\suite.ps1 $($server.Host):$($server.Port)"
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true

    $process = [Diagnostics.Process]::Start($start)
    $stderr = $process.StandardError.ReadToEndAsync()
    while ($null -ne ($line = $process.StandardOutput.ReadLine())) {
        Write-Output $line
    }
    $process.WaitForExit()
    [Console]::Error.Write($stderr.GetAwaiter().GetResult())
    exit $process.ExitCode
} finally {
    if ($process) {
        $process.Dispose()
    }
    if ($user) {
        Remove-LocalUser -InputObject $user
    }
    Remove-Item $suite -Recurse -Force
}
