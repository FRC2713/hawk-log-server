param(
    [Parameter(Mandatory = $true)][string]$PackageDirectory,
    [Parameter(Mandatory = $true)][string]$EvidenceDirectory,
    [string]$PrivateHoot,
    [string]$PrivateWpilog
)
$ErrorActionPreference = 'Stop'
$packagePath = (Resolve-Path -LiteralPath $PackageDirectory).Path
$executable = Join-Path $packagePath 'hawk-scope.exe'
if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) { throw 'Package must contain hawk-scope.exe' }
$adjacentRuntime = Join-Path $packagePath 'runtime/windows_amd64'
foreach ($relative in @('runtime/windows_amd64/ducklake.duckdb_extension', 'runtime/windows_amd64/sqlite_scanner.duckdb_extension', 'runtime/windows_amd64/manifest.json', 'package-manifest.json')) {
    if (-not (Test-Path -LiteralPath (Join-Path $packagePath $relative) -PathType Leaf)) {
        throw "Incomplete application package: $relative is missing"
    }
}
$packageManifest = Get-Content -LiteralPath (Join-Path $packagePath 'package-manifest.json') -Raw | ConvertFrom-Json
foreach ($entry in $packageManifest.files.PSObject.Properties) {
    if ((Get-FileHash -LiteralPath (Join-Path $packagePath $entry.Name)).Hash -ine $entry.Value) {
        throw "Package hash mismatch: $($entry.Name)"
    }
}
$runtimeManifest = Get-Content -LiteralPath (Join-Path $adjacentRuntime 'manifest.json') -Raw | ConvertFrom-Json
foreach ($extension in @('ducklake.duckdb_extension', 'sqlite_scanner.duckdb_extension')) {
    if ((Get-FileHash -LiteralPath (Join-Path $adjacentRuntime $extension)).Hash -ine $runtimeManifest.extensions.$extension) {
        throw "Packaged extension hash does not match its manifest: $extension"
    }
}
$evidencePath = [IO.Path]::GetFullPath($EvidenceDirectory)
if (Test-Path -LiteralPath $evidencePath) { throw 'EvidenceDirectory must be new; existing data is never overwritten' }
New-Item -ItemType Directory -Path $evidencePath | Out-Null
$libraryPath = Join-Path $evidencePath 'library'
$fixturePath = Join-Path $evidencePath 'acceptance.wpilog'
$operations = [Collections.Generic.List[object]]::new()
$fixtureHashes = [ordered]@{}
$privateScope = 'not supplied'


function Assert-Check([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

function Invoke-Hawk([string[]]$Arguments, [switch]$ExpectFailure) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $budget = if ($Arguments[0] -in @('backup', 'restore')) { 120 } else { 30 }
    $lines = & $executable --library $libraryPath --timeout-seconds $budget @Arguments
    $exitCode = $LASTEXITCODE
    $timer.Stop()
    $result = ($lines -join "`n") | ConvertFrom-Json
    $operations.Add([ordered]@{ arguments = $Arguments; library = $libraryPath; seconds = $timer.Elapsed.TotalSeconds; exit_code = $exitCode; response = $result })
    $operations | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath (Join-Path $evidencePath 'operations.json') -Encoding UTF8
    Assert-Check ($timer.Elapsed.TotalSeconds -le $budget) "Operation exceeded installed $budget-second budget: $Arguments"
    if ($ExpectFailure) {
        Assert-Check ($exitCode -ne 0 -and -not $result.ok) "Expected refusal: $Arguments"
    } else {
        Assert-Check ($exitCode -eq 0 -and $result.ok) "Command failed: $Arguments; $($result.error.message)"
    }
    return $result
}

function Write-Record([IO.BinaryWriter]$Writer, [uint32]$Entry, [uint64]$Time, [byte[]]$Payload) {
    $Writer.Write([byte]0x7f)
    $Writer.Write($Entry)
    $Writer.Write([uint32]$Payload.Length)
    $Writer.Write($Time)
    $Writer.Write($Payload)
}

function Write-Start([IO.BinaryWriter]$Writer, [uint32]$Entry, [string]$Name, [string]$Kind) {
    $buffer = New-Object IO.MemoryStream
    $payload = New-Object IO.BinaryWriter($buffer)
    try {
        $payload.Write([byte]0)
        $payload.Write($Entry)
        foreach ($value in @($Name, $Kind, '')) {
            $encoded = [Text.Encoding]::UTF8.GetBytes($value)
            $payload.Write([uint32]$encoded.Length)
            $payload.Write($encoded)
        }
        $payload.Flush()
        Write-Record $Writer 0 0 $buffer.ToArray()
    } finally {
        $payload.Dispose()
        $buffer.Dispose()
    }
}

$stream = [IO.File]::Open($fixturePath, [IO.FileMode]::CreateNew)
$writer = New-Object IO.BinaryWriter($stream)
try {
    $writer.Write([Text.Encoding]::ASCII.GetBytes('WPILOG'))
    $writer.Write([uint16]0x0100)
    $writer.Write([uint32]0)
    Write-Start $writer 1 '/DriverStation/EventName' 'string'
    Write-Record $writer 1 1 ([Text.Encoding]::UTF8.GetBytes('PACKAGE-CHECK'))
    Write-Start $writer 2 '/DriverStation/MatchNumber' 'int64'
    Write-Record $writer 2 2 ([BitConverter]::GetBytes([int64]5))
    Write-Start $writer 3 '/DriverStation/MatchType' 'int64'
    Write-Record $writer 3 3 ([BitConverter]::GetBytes([int64]2))
    Write-Start $writer 4 '/value' 'int64'
    Write-Record $writer 4 10 ([BitConverter]::GetBytes([int64]9007199254740993))
    Write-Record $writer 4 10 ([BitConverter]::GetBytes([int64]42))
    Write-Start $writer 5 '/opaque' 'struct:Missing'
    Write-Record $writer 5 11 ([byte[]]@(0, 255, 1))
} finally {
    $writer.Dispose()
    $stream.Dispose()
}

$previousRuntime = [Environment]::GetEnvironmentVariable('HAWK_SCOPE_RUNTIME')
try {
    Remove-Item Env:HAWK_SCOPE_RUNTIME -ErrorAction SilentlyContinue
    Push-Location -LiteralPath $evidencePath
    try {
        $created = Invoke-Hawk @('robot', 'create', '--name', 'Installed acceptance', '--season', '2026')
        $robot = $created.data.robot_id
        $imported = Invoke-Hawk @('import', '--robot', $robot, $fixturePath)
        Assert-Check ($imported.data.status -eq 'imported' -and $imported.data.observations -eq 6) 'Wrong import outcome'
        $sessions = Invoke-Hawk @('catalog', 'sessions', '--robot', $robot)
        Assert-Check ($sessions.data.rows.Count -eq 1) 'Expected one reopened session'
        Assert-Check ($sessions.data.rows[0][2] -eq 'match' -and $sessions.data.rows[0][3] -eq 'PACKAGE-CHECK' -and $sessions.data.rows[0][4] -eq '5') 'Match identity did not survive reopening'
        $schema = Invoke-Hawk @('schema', '--robot', $robot)
        $fields = $schema.data.fields
        Assert-Check ($fields.complete) 'Field discovery was truncated'
        $names = @($fields.columns | ForEach-Object { $_.name })
        $nameIndex = [Array]::IndexOf($names, 'name')
        $columnIndex = [Array]::IndexOf($names, 'column_name')
        $valueField = @($fields.rows | Where-Object { $_[$nameIndex] -eq '/value' })[0]
        $opaqueField = @($fields.rows | Where-Object { $_[$nameIndex] -eq '/opaque' })[0]
        $column = $valueField[$columnIndex]
        $relation = $schema.data.relation
        $values = Invoke-Hawk @('query', '--sql', "SELECT $column FROM $relation WHERE $column IS NOT NULL ORDER BY _hs_source_sequence")
        Assert-Check ($values.data.complete -and $values.data.rows.Count -eq 2) 'Wrong value row count'
        Assert-Check ($values.data.rows[0][0] -is [string] -and $values.data.rows[1][0] -is [string]) 'BIGINT results must use decimal strings'
        Assert-Check ([string]::Equals($values.data.rows[0][0], '9007199254740993', [StringComparison]::Ordinal) -and [string]::Equals($values.data.rows[1][0], '42', [StringComparison]::Ordinal)) 'Integer precision or equal-time observations were lost'
        $opaqueColumn = $opaqueField[$columnIndex]
        $opaque = Invoke-Hawk @('query', '--sql', "SELECT $opaqueColumn FROM $relation WHERE $opaqueColumn IS NOT NULL")
        Assert-Check ($opaque.data.rows[0][0] -ceq 'AP8B') 'Opaque bytes changed'
        $duplicate = Invoke-Hawk @('import', '--robot', $robot, $fixturePath)
        Assert-Check ($duplicate.data.status -eq 'duplicate_skipped') 'Duplicate added data'
        $refused = Invoke-Hawk -Arguments @('query', '--sql', 'DELETE FROM catalog.sources') -ExpectFailure
        Assert-Check ($refused.error.code -eq 'read_only_violation') 'Mutation was not rejected by the shared boundary'
        $sources = Invoke-Hawk @('catalog', 'sources')
        Assert-Check ($sources.data.rows.Count -eq 1) 'Duplicate/mutation changed committed sources'
        $retained = Join-Path $libraryPath "originals/$($imported.data.source_id).wpilog"
        Assert-Check ((Get-FileHash -LiteralPath $fixturePath).Hash -eq (Get-FileHash -LiteralPath $retained).Hash) 'Retained source bytes differ'
        # Mixed loose intake and retry: the failed file must not roll back its sibling.
        $hootPath = Join-Path $evidencePath 'synthetic-two-double.hoot'
        Copy-Item -LiteralPath (Join-Path $packagePath 'verification/synthetic-two-double.hoot') -Destination $hootPath
        $mixedWpilog = Join-Path $evidencePath 'mixed-values.wpilog'
        Copy-Item -LiteralPath $fixturePath -Destination $mixedWpilog
        $append = [IO.BinaryWriter]::new([IO.File]::Open($mixedWpilog, [IO.FileMode]::Append))
        try { Write-Record $append 4 12 ([BitConverter]::GetBytes([int64]43)) } finally { $append.Dispose() }
        $invalidPath = Join-Path $evidencePath 'invalid.wpilog'
        [IO.File]::WriteAllText($invalidPath, 'invalid')
        $manifestPath = Join-Path $evidencePath 'mixed.json'
        $request = @{ groups = @(
            @{ inputs = @($mixedWpilog); robot_id = $robot },
            @{ inputs = @($hootPath); robot_id = $robot; destination = @{kind = 'create_session'; label = 'Installed practice'} },
            @{ inputs = @($invalidPath); robot_id = $robot }
        ) }
        [IO.File]::WriteAllText($manifestPath, ($request | ConvertTo-Json -Depth 10), [Text.UTF8Encoding]::new($false))
        $review = Invoke-Hawk @('import-review', '--manifest', $manifestPath)
        Assert-Check ($review.data.groups.Count -eq 3) 'Review lost requested groups'
        $afterReview = Invoke-Hawk @('catalog', 'sources', '--robot', $robot)
        Assert-Check ($afterReview.data.rows.Count -eq 1) 'Review published sources'
        $partial = Invoke-Hawk -Arguments @('import-execute', '--manifest', $manifestPath) -ExpectFailure
        Assert-Check ($partial.error.code -eq 'batch_incomplete') 'Expected partial batch'
        Assert-Check ($partial.error.details.files[0].data.status -eq 'imported' -and $partial.error.details.files[1].data.status -eq 'imported' -and $partial.error.details.files[2].error.code -eq 'decode') 'Wrong mixed outcomes'
        $mixedSource = $partial.error.details.files[0].data.source_id
        $hootSource = $partial.error.details.files[1].data.source_id
        $retry = Invoke-Hawk -Arguments @('import-execute', '--manifest', $manifestPath) -ExpectFailure
        Assert-Check ($retry.error.details.files[0].data.status -eq 'duplicate_skipped' -and $retry.error.details.files[0].data.source_id -eq $mixedSource) 'Retry changed mixed WPILog identity'
        Assert-Check ($retry.error.details.files[1].data.status -eq 'duplicate_skipped' -and $retry.error.details.files[1].data.source_id -eq $hootSource) 'Retry changed committed identity'
        $practice = Invoke-Hawk @('search', 'Installed practice', '--robot', $robot)
        $session = $practice.data.rows[0][0]
        $null = Invoke-Hawk @('practice', '--robot', $robot, '--session', $session, '--name', 'Drive tuning', '--tag', 'PID', '--tag', ' pid ')
        $practice = Invoke-Hawk @('search', 'pid', '--robot', $robot)
        Assert-Check ($practice.data.rows.Count -eq 1 -and $practice.data.rows[0][0] -eq $session -and $practice.data.rows[0][8] -eq '["pid"]') 'Practice metadata did not persist'
        $other = (Invoke-Hawk @('robot', 'create', '--name', 'Isolated Hoot', '--season', '2026')).data.robot_id
        $empty = Invoke-Hawk @('catalog', 'sources', '--robot', $other)
        Assert-Check ($empty.data.rows.Count -eq 0) 'Robot isolation failed'
        $denied = Invoke-Hawk -Arguments @('import', '--robot', $other, '--new-session', 'Hoot only', $hootPath) -ExpectFailure
        Assert-Check ($denied.error.code -eq 'batch_incomplete' -and $denied.error.details.files[0].error.code -eq 'required_choice') 'Cross-robot permission was bypassed'
        $only = Invoke-Hawk @('import', '--robot', $other, '--allow-additional-robot', '--new-session', 'Hoot only', $hootPath)
        Assert-Check ($only.data.files[0].data.status -eq 'imported') 'Hoot-only import failed'
        $otherRows = Invoke-Hawk @('query', '--sql', "SELECT DISTINCT _hs_robot_id FROM lake.raw.robot_$other")
        Assert-Check ($otherRows.data.rows.Count -eq 1 -and $otherRows.data.rows[0][0] -eq $other) 'Raw relation leaked another robot'
        $aSources = Invoke-Hawk @('catalog', 'sources', '--robot', $robot)
        Assert-Check ($aSources.data.rows.Count -eq 3) 'Cross-robot import changed primary robot'

        # Independent fixture expectations must pass before their rows become a lifecycle oracle.
        $mixedCount = Invoke-Hawk @('query', '--sql', "SELECT count(*) FROM lake.raw.robot_$robot WHERE _hs_source_id='$mixedSource'")
        Assert-Check ($partial.error.details.files[0].data.observations -eq 7 -and $mixedCount.data.rows[0][0] -ceq '7') 'Mixed WPILog must retain all seven observations'
        $mixedField = Invoke-Hawk @('query', '--sql', "SELECT column_name FROM catalog.fields WHERE source_id='$mixedSource' AND name='/value'")
        Assert-Check ($mixedField.data.rows.Count -eq 1) 'Mixed WPILog value field missing or duplicated'
        $mixedColumn = $mixedField.data.rows[0][0]
        $mixedValues = Invoke-Hawk @('query', '--sql', "SELECT _hs_source_time_us,$mixedColumn FROM lake.raw.robot_$robot WHERE _hs_source_id='$mixedSource' AND $mixedColumn IS NOT NULL ORDER BY _hs_source_sequence")
        Assert-Check ($mixedValues.data.complete -and $mixedValues.data.rows.Count -eq 3) 'Mixed WPILog value observations missing'
        $expectedTimes = @('10', '10', '12')
        $expectedValues = @('9007199254740993', '42', '43')
        for ($i = 0; $i -lt 3; $i++) {
            Assert-Check ($mixedValues.data.rows[$i][0] -is [string] -and $mixedValues.data.rows[$i][0] -ceq $expectedTimes[$i] -and $mixedValues.data.rows[$i][1] -is [string] -and $mixedValues.data.rows[$i][1] -ceq $expectedValues[$i]) 'Mixed WPILog exact ordered timestamp/value changed'
        }
        # Pinned HootReader raw updates, independently read from synthetic-two-double.hoot:
        # raw_id 130816, name x, double; (937511 us, 1.0), (968018 us, 2.0).
        foreach ($binding in @(@($robot, $hootSource), @($other, $only.data.files[0].data.source_id))) {
            $hootRobot = $binding[0]
            $source = $binding[1]
            $hootCount = Invoke-Hawk @('query', '--sql', "SELECT count(*) FROM lake.raw.robot_$hootRobot WHERE _hs_source_id='$source'")
            Assert-Check ($hootCount.data.rows[0][0] -ceq '2') 'Hoot must retain both observations'
            $hootField = Invoke-Hawk @('query', '--sql', "SELECT column_name FROM catalog.fields WHERE source_id='$source' AND entry_id=130816 AND name='x' AND declared_type='double'")
            Assert-Check ($hootField.data.rows.Count -eq 1) 'Expected Hoot double field missing or duplicated'
            $hootColumn = $hootField.data.rows[0][0]
            $hootValues = Invoke-Hawk @('query', '--sql', "SELECT _hs_source_sequence,_hs_source_time_us,$hootColumn FROM lake.raw.robot_$hootRobot WHERE _hs_source_id='$source' ORDER BY _hs_source_sequence")
            Assert-Check ($hootValues.data.complete -and $hootValues.data.rows.Count -eq 2 -and $hootValues.data.columns[2].logical_type -eq 'DOUBLE') 'Wrong Hoot raw result shape'
            $expectedHootTimes = @('937511', '968018')
            for ($i = 0; $i -lt 2; $i++) {
                Assert-Check ($hootValues.data.rows[$i][0] -ceq [string]$i -and $hootValues.data.rows[$i][1] -ceq $expectedHootTimes[$i] -and $hootValues.data.rows[$i][2] -eq ($i + 1)) 'Hoot exact ordered timestamp/value changed'
            }
        }

        # Capture exact observations and stable metadata independently of query execution IDs.
        $queries = @(
            "SELECT * FROM lake.raw.robot_$robot ORDER BY _hs_source_id,_hs_source_sequence",
            "SELECT * FROM lake.raw.robot_$other ORDER BY _hs_source_id,_hs_source_sequence",
            'SELECT id,robot_id,recording_id,sha256,byte_length,original_path FROM catalog.sources JOIN catalog.files USING(sha256) ORDER BY id',
            'SELECT * FROM catalog.source_provenance ORDER BY source_id',
            'SELECT * FROM catalog.sessions ORDER BY id',
            'SELECT * FROM catalog.practice_metadata ORDER BY session_id',
            'SELECT * FROM catalog.recordings ORDER BY id',
            'SELECT * FROM catalog.fields ORDER BY robot_id,column_name,id',
            'SELECT * FROM catalog.controls ORDER BY source_id,record_sequence'
        )
        $baseline = @($queries | ForEach-Object {
            $q = Invoke-Hawk @('query', '--sql', $_)
            Assert-Check $q.data.complete 'Lifecycle baseline truncated'
            [ordered]@{ columns = $q.data.columns; rows = $q.data.rows } | ConvertTo-Json -Depth 20 -Compress
        })
        foreach ($inputPath in @($fixturePath, $mixedWpilog, $hootPath)) {
            $fixtureHashes[[IO.Path]::GetFileName($inputPath)] = (Get-FileHash -LiteralPath $inputPath).Hash
            # Rename only disposable verifier copies. Never touch private inputs or packaged fixtures.
            Move-Item -LiteralPath $inputPath -Destination "$inputPath.unavailable"
        }
        $originalHashes = @{}
        Get-ChildItem -LiteralPath (Join-Path $libraryPath 'originals') -File | ForEach-Object { $originalHashes[$_.Name] = (Get-FileHash -LiteralPath $_.FullName).Hash }
        foreach ($source in @($imported.data.source_id, $mixedSource, $hootSource, $only.data.files[0].data.source_id)) {
            $regenerated = Invoke-Hawk @('regenerate', '--source', $source)
            Assert-Check ($regenerated.data.status -eq 'regenerated') 'Regeneration failed'
        }
        function Assert-Lifecycle {
            for ($i = 0; $i -lt $queries.Count; $i++) {
                $q = Invoke-Hawk @('query', '--sql', $queries[$i])
                $actual = [ordered]@{ columns = $q.data.columns; rows = $q.data.rows } | ConvertTo-Json -Depth 20 -Compress
                Assert-Check ($q.data.complete -and $actual -ceq $baseline[$i]) "Lifecycle changed exact rows: $($queries[$i])"
            }
            foreach ($name in $originalHashes.Keys) {
                Assert-Check ((Get-FileHash -LiteralPath (Join-Path $libraryPath "originals/$name")).Hash -eq $originalHashes[$name]) "Managed original changed: $name"
            }
        }
        Assert-Lifecycle
        $backupPath = Join-Path $evidencePath 'backup'
        $null = Invoke-Hawk @('backup', '--destination', $backupPath)
        $null = Invoke-Hawk @('maintenance')
        Assert-Lifecycle
        $sourceLibrary = $libraryPath
        $libraryPath = Join-Path $evidencePath 'restored-library'
        $null = Invoke-Hawk @('restore', '--backup', $backupPath)
        Assert-Lifecycle
        $null = Invoke-Hawk @('regenerate', '--source', $hootSource)
        $null = Invoke-Hawk @('maintenance')
        Assert-Lifecycle
        $libraryPath = $sourceLibrary

        if ($PrivateHoot -or $PrivateWpilog) {
            $privateInputs = @()
            if ($PrivateHoot) {
                Assert-Check ((Get-Item -LiteralPath $PrivateHoot).Length -eq 81920) 'Private Hoot smoke requires the bounded Q48 rio fixture'
                $privateInputs += $PrivateHoot
            }
            if ($PrivateWpilog) {
                Assert-Check ((Get-Item -LiteralPath $PrivateWpilog).Length -eq 1507328) 'Private WPILog smoke requires the bounded Q48 fixture'
                $privateInputs += $PrivateWpilog
            }
            $privateScope = 'local private Q48 loose inputs, not an intact native run; packaged import and bounded query; see fixture hashes for inputs exercised'
            $libraryPath = Join-Path $evidencePath 'private-library'
            $privateRobot = (Invoke-Hawk @('robot', 'create', '--name', 'Private Q48', '--season', '2026')).data.robot_id
            foreach ($inputPath in $privateInputs) {
                $privateImport = Invoke-Hawk (@('import', '--robot', $privateRobot, '--new-session', 'Q48 bounded smoke') + @($inputPath))
                Assert-Check $privateImport.data.complete 'Private smoke import incomplete'
                $fixtureHashes[[IO.Path]::GetFileName($inputPath)] = (Get-FileHash -LiteralPath $inputPath).Hash
            }
            $privateCount = Invoke-Hawk @('query', '--sql', "SELECT count(*) FROM lake.raw.robot_$privateRobot")
            Assert-Check ([int64]$privateCount.data.rows[0][0] -gt 0) 'Private smoke has no observations'
            $libraryPath = $sourceLibrary
        }
        $runtime = Invoke-Hawk @('runtime')
        Assert-Check ($runtime.data.sqlite_version -eq '3.54.1' -and $runtime.data.journal_mode -eq 'wal') 'Wrong packaged SQLite/WAL runtime'
        $evidence = [ordered]@{
            status = 'passed'
            operation_budget_seconds = 30
            archive_budget_seconds = 120
            operations = $operations.Count
            fixture_sha256 = $fixtureHashes
            private_scope = $privateScope
            adjacent_runtime = $adjacentRuntime
            runtime_override = 'cleared during verification'
            working_directory = $evidencePath
            native_human_acceptance = 'pending'
            network_isolation = 'not exercised'
            utc = [DateTime]::UtcNow.ToString('o')
            os = [Environment]::OSVersion.VersionString
            architecture = $env:PROCESSOR_ARCHITECTURE
            package_manifest_sha256 = (Get-FileHash -LiteralPath (Join-Path $packagePath 'package-manifest.json')).Hash
            executable_sha256 = (Get-FileHash -LiteralPath $executable).Hash
            package_directory = $packagePath
            runtime = $runtime.data
            scope = 'Integrated installed CLI with adjacent runtime and named synthetic sources; host cleanliness, network isolation and native human UI checks are separate evidence.'
        }
        $evidence | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath (Join-Path $evidencePath 'verification.json') -Encoding UTF8
        Write-Output "Installed CLI verification passed. Evidence: $evidencePath"
    } finally {
        Pop-Location
    }
} finally {
    if ($null -eq $previousRuntime) { Remove-Item Env:HAWK_SCOPE_RUNTIME -ErrorAction SilentlyContinue }
    else { [Environment]::SetEnvironmentVariable('HAWK_SCOPE_RUNTIME', $previousRuntime) }
}
