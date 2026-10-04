#requires -Version 7.0
[CmdletBinding()]
param(
    [ValidateSet('checks', 'selected', 'reliability', 'stress', 'benchmark', 'reference', 'rust', 'acceptance')]
    [string]$Suite = 'checks',
    [string]$Image = 'artifact-fs-local-tests',
    [string]$ArtifactsDirectory = '',
    [string]$TargetVolume = 'artifact-fs-rust-target',
    [ValidateRange(30, 10800)][int]$TimeoutSeconds = 2700,
    [switch]$NoBuild
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$repoDirectory = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
if (-not $ArtifactsDirectory) {
    $ArtifactsDirectory = Join-Path $repoDirectory ('test-results/' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + $Suite)
}
$ArtifactsDirectory = [IO.Path]::GetFullPath($ArtifactsDirectory)
[IO.Directory]::CreateDirectory($ArtifactsDirectory) | Out-Null
$containerName = 'artifact-fs-tests-' + [Guid]::NewGuid().ToString('N').Substring(0, 12)
$containerCreated = $false
$hostTimedOut = $false
$suiteExitCode = 1
Push-Location $repoDirectory
try {
    if (-not $NoBuild) {
        & docker build --file tests/docker/Dockerfile.linux-fuse --tag $Image . 2>&1 |
            Tee-Object -FilePath (Join-Path $ArtifactsDirectory 'build.log')
        if ($LASTEXITCODE -ne 0) { throw 'Docker test image build failed.' }
    }
    $imageId = & docker image inspect $Image --format '{{.Id}}'
    if ($LASTEXITCODE -ne 0) { throw 'Cannot inspect test image.' }
    $revision = & git rev-parse HEAD
    $dirty = & git status --short
    @{
        suite = $Suite; image = $Image; image_id = $imageId; revision = $revision
        working_tree = @($dirty); started_utc = [DateTime]::UtcNow.ToString('o')
        timeout_seconds = $TimeoutSeconds; reused_image = [bool]$NoBuild
    } | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $ArtifactsDirectory 'run.json')

    $dockerArguments = @('create', '--name', $containerName, '--init', '--cap-add', 'SYS_ADMIN',
        '--device', '/dev/fuse', '--tmpfs', '/faults:rw,size=16m,mode=1777',
        '-v', ($TargetVolume + ':/work/target'),
        '-v', ($TargetVolume + '-go-build:/go-cache'), '-e', 'GOCACHE=/go-cache',
        '-v', ($TargetVolume + '-go-modules:/go-modules'), '-e', 'GOMODCACHE=/go-modules',
        '-e', 'AFS_FAULT_DIR=/faults',
        '-e', 'AFS_TEST_ARTIFACT_DIR=/artifacts')
    foreach ($setting in @('AFS_SEQUENCE_SEED', 'AFS_SEQUENCE_STEPS', 'AFS_STRESS_CYCLES')) {
        $settingValue = [Environment]::GetEnvironmentVariable($setting)
        if ($settingValue) { $dockerArguments += @('-e', ($setting + '=' + $settingValue)) }
    }
    $dockerArguments += @('--entrypoint', 'timeout', $Image, '--signal=TERM', '--kill-after=10s',
        ($TimeoutSeconds.ToString() + 's'), 'sh', 'tests/docker/run-linux.sh', $Suite)
    & docker @dockerArguments | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Cannot create test container.' }
    $containerCreated = $true
    & docker start $containerName | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Cannot start test container.' }
    Write-Host "Running $Suite in $containerName. Artifacts: $ArtifactsDirectory"
    Write-Host "Follow live output with: docker logs --follow $containerName"
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds + 20)
    do {
        Start-Sleep -Seconds 2
        $running = & docker inspect $containerName --format '{{.State.Running}}'
        if ($LASTEXITCODE -ne 0) { throw 'Cannot inspect running test container.' }
        if ([DateTime]::UtcNow -gt $deadline) {
            $hostTimedOut = $true
            Write-Warning 'Host watchdog expired; killing the owned test container.'
            & docker kill $containerName | Out-Null
            if ($LASTEXITCODE -ne 0) { Write-Warning 'Host watchdog could not kill its container.' }
            break
        }
    } while ($running -eq 'true')
    $exitText = & docker inspect $containerName --format '{{.State.ExitCode}}'
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read test exit code.' }
    $suiteExitCode = if ($hostTimedOut) { 124 } else { [int]$exitText }
}
finally {
    if ($containerCreated) {
        & docker logs $containerName 2>&1 | Tee-Object -FilePath (Join-Path $ArtifactsDirectory 'console.log')
        if ($LASTEXITCODE -ne 0) { $suiteExitCode = 1; Write-Warning 'Container log export failed.' }
        & docker cp ($containerName + ':/artifacts/.') $ArtifactsDirectory
        if ($LASTEXITCODE -ne 0) { $suiteExitCode = 1; Write-Warning 'Test artifact export failed.' }
        & docker rm --force $containerName | Out-Null
        if ($LASTEXITCODE -ne 0) { $suiteExitCode = 1; Write-Warning 'Owned test container cleanup failed.' }
    }
    Pop-Location
    Write-Host "Suite exit code: $suiteExitCode. Evidence: $ArtifactsDirectory"
}
exit $suiteExitCode
