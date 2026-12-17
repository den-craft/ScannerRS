#Requires -Version 7.0

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

if (-not $IsWindows) {
    throw 'Scanner RS releases must be built and signed on Windows.'
}

function New-ReleaseSignature {
    param($Minisign, $ProtectedKey, $Exe, $Signature, $Comment)

    $pipeName = 'ScannerRS-Release-' + [Guid]::NewGuid().ToString('N')
    $options = [IO.Pipes.PipeOptions]::CurrentUserOnly -bor [IO.Pipes.PipeOptions]::Asynchronous
    $pipe = [IO.Pipes.NamedPipeServerStream]::new(
        $pipeName, [IO.Pipes.PipeDirection]::Out, 1, [IO.Pipes.PipeTransmissionMode]::Byte, $options
    )
    $timeout = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds(10))
    $signer = $null
    $keyBytes = $null
    try {
        $start = [Diagnostics.ProcessStartInfo]::new($Minisign)
        $start.UseShellExecute = $false
        $start.CreateNoWindow = $true
        foreach ($argument in @('-S', '-s', ('\\.\pipe\' + $pipeName), '-m', $Exe, '-x', $Signature, '-t', $Comment)) {
            $start.ArgumentList.Add($argument)
        }

        $connected = $pipe.WaitForConnectionAsync($timeout.Token)
        $signer = [Diagnostics.Process]::Start($start)
        $connected.GetAwaiter().GetResult()

        # Send the DPAPI key over a current-user-only pipe without a plaintext file.
        $encrypted = [IO.File]::ReadAllBytes($ProtectedKey)
        $keyBytes = [Security.Cryptography.ProtectedData]::Unprotect(
            $encrypted, $null, [Security.Cryptography.DataProtectionScope]::CurrentUser
        )
        $pipe.Write($keyBytes, 0, $keyBytes.Length)
        $pipe.Dispose()

        if (-not $signer.WaitForExit(10000) -or $signer.ExitCode -ne 0) {
            throw 'Minisign failed to sign the executable.'
        }
    } finally {
        if ($null -ne $keyBytes) { [Array]::Clear($keyBytes, 0, $keyBytes.Length) }
        $pipe.Dispose()
        $timeout.Dispose()
        if ($null -ne $signer) {
            if (-not $signer.HasExited) { $signer.Kill() }
            $signer.Dispose()
        }
    }
}

$root = Split-Path -Parent $PSScriptRoot
$signingDir = Join-Path $env:LOCALAPPDATA 'ScannerRS\Signing'
$minisign = (Get-Item -LiteralPath (Join-Path $signingDir 'bin\minisign.exe')).FullName
$protectedKey = (Get-Item -LiteralPath (Join-Path $signingDir 'minisign.key.dpapi')).FullName
$publicKey = Join-Path $root 'assets\ScannerRS-minisign.pub'
$embeddedKey = (Get-Content -LiteralPath $publicKey)[1].Trim()
if ($embeddedKey -cne (Get-Content -LiteralPath (Join-Path $signingDir 'ScannerRS-minisign.pub'))[1].Trim()) {
    throw 'The local signing public key differs from the repository public key.'
}

$cargo = Get-Command cargo.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
$cargoPath = if ($cargo) { $cargo.Source } else { (Get-Item -LiteralPath "$env:USERPROFILE\.cargo\bin\cargo.exe").FullName }
$target = 'x86_64-pc-windows-msvc'
$targetDir = Join-Path $root 'target'
$previousKey = $env:SCANNER_RS_UPDATE_PUBLIC_KEY
$staging = $null

Push-Location -LiteralPath $root
try {
    $metadata = & $cargoPath metadata --no-deps --format-version 1 --locked
    if ($LASTEXITCODE -ne 0) { throw 'Cargo could not read release metadata.' }
    $version = ($metadata | ConvertFrom-Json).packages.Where({ $_.name -eq 'scanner-rs' })[0].version
    if ($version -cnotmatch '^\d+\.\d+\.\d+$') { throw "Expected a stable Scanner RS version, got '$version'." }

    $env:SCANNER_RS_UPDATE_PUBLIC_KEY = $embeddedKey
    & $cargoPath test --release --locked --target $target --target-dir $targetDir
    if ($LASTEXITCODE -ne 0) { throw 'Release tests failed.' }
    & $cargoPath build --release --locked --target $target --target-dir $targetDir
    if ($LASTEXITCODE -ne 0) { throw 'Release build failed.' }

    $builtExe = Get-Item -LiteralPath (Join-Path $targetDir "$target\release\ScannerRS.exe")
    if ($builtExe.VersionInfo.FileVersion -cne $version) { throw 'Executable version differs from Cargo metadata.' }

    $outputRoot = Join-Path $targetDir 'signed'
    $id = [Guid]::NewGuid().ToString('N').Substring(0, 8)
    $staging = Join-Path $outputRoot ".building-$id"
    $destination = Join-Path $outputRoot "v$version-$id"
    [void][IO.Directory]::CreateDirectory($staging)
    $exe = Join-Path $staging 'ScannerRS.exe'
    $signature = Join-Path $staging 'ScannerRS.exe.minisig'
    $comment = "ScannerRS.exe v$version"
    [IO.File]::Copy($builtExe.FullName, $exe)

    New-ReleaseSignature -Minisign $minisign -ProtectedKey $protectedKey -Exe $exe -Signature $signature -Comment $comment
    $verifiedComment = & $minisign -V -H -Q -m $exe -x $signature -p $publicKey
    if ($LASTEXITCODE -ne 0 -or ($verifiedComment -join "`n") -cne $comment) {
        throw 'Minisign could not verify the release signature and version comment.'
    }

    [IO.Directory]::Move($staging, $destination)
    $staging = $null
    Write-Output "Verified signed release v$version"
    Write-Output (Join-Path $destination 'ScannerRS.exe')
    Write-Output (Join-Path $destination 'ScannerRS.exe.minisig')
} finally {
    $env:SCANNER_RS_UPDATE_PUBLIC_KEY = $previousKey
    Pop-Location
    if ($staging -and [IO.Directory]::Exists($staging)) {
        [IO.File]::Delete((Join-Path $staging 'ScannerRS.exe'))
        [IO.File]::Delete((Join-Path $staging 'ScannerRS.exe.minisig'))
        [IO.Directory]::Delete($staging)
    }
}
