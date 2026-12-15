param(
    [Parameter(Mandatory = $true)][string]$PackageDirectory,
    [Parameter(Mandatory = $true)][string]$EvidenceDirectory
)
$ErrorActionPreference = 'Stop'
$packagePath = (Resolve-Path -LiteralPath $PackageDirectory).Path
$executablePath = Join-Path $packagePath 'hawk-scope.exe'
$manifestPath = Join-Path $packagePath 'package-manifest.json'
$manifest = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
foreach ($entry in $manifest.files.PSObject.Properties) {
    if ((Get-FileHash -LiteralPath (Join-Path $packagePath $entry.Name)).Hash -ine $entry.Value) { throw "Package hash mismatch: $($entry.Name)" }
}
foreach ($name in @('hawk-scope.exe','runtime/windows_amd64/manifest.json','runtime/windows_amd64/ducklake.duckdb_extension','runtime/windows_amd64/sqlite_scanner.duckdb_extension','verification/comparison-expected.json')) {
    if (-not $manifest.files.PSObject.Properties[$name]) { throw "Package manifest missing: $name" }
}
$evidencePath = [IO.Path]::GetFullPath($EvidenceDirectory)
if (Test-Path -LiteralPath $evidencePath) { throw 'Evidence directory must be new' }
New-Item -ItemType Directory -Path $evidencePath | Out-Null
$libraryPath = Join-Path $evidencePath 'library'
$operations = [Collections.Generic.List[object]]::new()
function Assert-Check([bool]$Condition, [string]$Message) { if (-not $Condition) { throw $Message } }
function Invoke-Hawk([string[]]$Arguments, [switch]$ExpectFailure) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $budget = if ($Arguments[0] -in @('backup', 'restore')) { 120 } else { 30 }
    $info = New-Object Diagnostics.ProcessStartInfo
    $info.FileName = $executablePath
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    # SQL is passed in a file. Windows paths cannot contain quotes; reject any
    # unexpected quote rather than attempting a second command interpreter.
    $allArgs = @('--library', $libraryPath, '--timeout-seconds', [string]$budget) + $Arguments
    foreach ($argument in $allArgs) { if ($argument.Contains('"')) { throw 'Unexpected quote in argument' } }
    $info.Arguments = ($allArgs | ForEach-Object { '"' + $_ + '"' }) -join ' '
    $process = [Diagnostics.Process]::Start($info)
    $stdout = $null
    $stderr = $null
    $result = $null
    $diagnostic = $null
    $timedOut = $false
    try {
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit($budget * 1000)) {
            $timedOut = $true
            $process.Kill()
            $process.WaitForExit()
            throw "$budget-second command deadline exceeded: $Arguments"
        }
        if ([string]::IsNullOrWhiteSpace($stdout.Result)) { throw 'Command returned no JSON output' }
        $result = $stdout.Result | ConvertFrom-Json
        if ($ExpectFailure) {
            Assert-Check ($process.ExitCode -ne 0 -and -not $result.ok) "Expected failure: $Arguments"
        } elseif ($process.ExitCode -ne 0 -or -not $result.ok) { throw "Command failed: $Arguments $($stderr.Result) $($result.error.message)" }
        if ($timer.Elapsed.TotalSeconds -gt $budget) { throw "Operation exceeded $budget-second budget" }
        return $result
    } catch {
        $diagnostic = $_.Exception.Message
        throw
    } finally {
        $timer.Stop()
        try {
            # Persist the first failing attempt too, including timeout/parse diagnostics.
            $operations.Add([ordered]@{
                arguments=$Arguments; library=$libraryPath; seconds=$timer.Elapsed.TotalSeconds; budget_seconds=$budget
                exit_code=$(if ($process.HasExited) { $process.ExitCode } else { $null })
                response=$result; timed_out=$timedOut; diagnostic=$diagnostic
                stdout=$(if ($null -ne $stdout -and $process.HasExited) { $stdout.Result } else { $null })
                stderr=$(if ($null -ne $stderr -and $process.HasExited) { $stderr.Result } else { $null })
            })
            $operations | ConvertTo-Json -Depth 40 | Set-Content -LiteralPath (Join-Path $evidencePath 'operations.json') -Encoding UTF8
        } finally { $process.Dispose() }
    }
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


function Write-Fixture([string]$Path, [string]$Name, [object[]]$Rows) {
    $stream = [IO.File]::Open($Path, [IO.FileMode]::CreateNew)
    $writer = New-Object IO.BinaryWriter($stream)
    try {
        $writer.Write([Text.Encoding]::ASCII.GetBytes('WPILOG'))
        $writer.Write([uint16]0x0100)
        $writer.Write([uint32]0)
        Write-Start $writer 1 $Name 'int64'
        Write-Start $writer 2 'y' 'int64'
        foreach ($row in $Rows) { Write-Record $writer ([uint32]$row[0]) ([uint64]$row[1]) ([BitConverter]::GetBytes([int64]$row[2])) }
    } finally { $writer.Dispose(); $stream.Dispose() }
}
function Query([string]$Sql, [string]$Name) {
    $path = Join-Path $evidencePath "$Name.sql"
    [IO.File]::WriteAllText($path, $Sql, (New-Object Text.UTF8Encoding($false)))
    $result = Invoke-Hawk @('query','--file',$path)
    Assert-Check $result.data.complete "Truncated query: $Name"
    return $result.data
}
function Objects($Result) {
    foreach ($row in $Result.rows) {
        $item = @{}
        for ($i=0; $i -lt $Result.columns.Count; $i++) { $item[$Result.columns[$i].name] = $row[$i] }
        [pscustomobject]$item
    }
}
function Quote-Identifier([string]$Name) { return '"' + $Name.Replace('"','""') + '"' }
function Json($Value) { ConvertTo-Json -InputObject $Value -Depth 40 -Compress }
function Assert-Rows($Result, $Expected, [string]$Name) {
    Assert-Check ($Result.complete -and (Json $Result.rows) -ceq (Json $Expected)) "Literal row mismatch: $Name"
}
$previousRuntime = $env:HAWK_SCOPE_RUNTIME
try {
    Remove-Item Env:HAWK_SCOPE_RUNTIME -ErrorAction SilentlyContinue
    Push-Location $evidencePath
    try {
        $a = Join-Path $evidencePath 'comparison-old.wpilog'
        $b = Join-Path $evidencePath 'comparison-reference.wpilog'
        $c = Join-Path $evidencePath 'comparison-new.wpilog'
        Write-Fixture $a 'old_speed' @(@(1,10,9007199254740993L),@(1,10,42),@(2,20,7))
        Write-Fixture $b 'reference_speed' @(@(1,10,3),@(2,20,4))
        Write-Fixture $c 'new_speed' @(@(1,110,5),@(2,120,6),@(2,2,9),@(1,3,8))
        $robot = (Invoke-Hawk @('robot','create','--name','Comparison','--season','2026')).data.robot_id
        $first = (Invoke-Hawk @('import','--robot',$robot,'--new-session','Session A',$a)).data.files[0].data.source_id
        $reference = (Invoke-Hawk @('import','--robot',$robot,'--new-session','Session B',$b)).data.files[0].data.source_id
        $sources = @(Objects (Query 'SELECT id,robot_id,recording_id,sha256,byte_length,original_path FROM catalog.sources JOIN catalog.files USING(sha256) ORDER BY id' 'sources-before-target'))
        $referenceRecording = @($sources | Where-Object id -eq $reference)[0].recording_id
        $session = (Query "SELECT session_id FROM catalog.recordings WHERE id='$referenceRecording'" 'session-b').rows[0][0]
        $target = (Invoke-Hawk @('import','--robot',$robot,'--session',$session,$c)).data.files[0].data.source_id
        $schema = (Invoke-Hawk @('schema','--robot',$robot)).data
        $fields = @(Objects $schema.fields)
        $sourceIds = @($first,$reference,$target)
        $fieldNames = @('old_speed','reference_speed','new_speed')
        $bindings = @()
        $discovery = (Invoke-Hawk @('names','discover','--robot',$robot)).data
        $robotKey = @($discovery.robots | Where-Object entity_id -eq $robot)[0].key
        $tokens = @{ ROBOT=$robot; ROBOT_KEY=$robotKey }
        $rawBranches = @()
        $branches = @()
        for ($i=0; $i -lt 3; $i++) {
            $id = $sourceIds[$i]
            $x = @($fields | Where-Object { $_.source_id -eq $id -and $_.name -eq $fieldNames[$i] })[0]
            $y = @($fields | Where-Object { $_.source_id -eq $id -and $_.name -eq 'y' })[0]
            Assert-Check ($null -ne $x -and $null -ne $y) 'Missing discovered field'
            $bindings += $x.id
            $metadata = (Query "SELECT r.session_id,s.recording_id FROM catalog.sources s JOIN catalog.recordings r ON r.id=s.recording_id WHERE s.id='$id'" "source-$i").rows[0]
            $label = @('A','B','C')[$i]
            $tokens["SOURCE_$label"]=$id; $tokens["SESSION_$label"]=$metadata[0]; $tokens["RECORDING_$label"]=$metadata[1]; $tokens["FIELD_$label"]=$x.id
            $sourceKey = @($discovery.sources | Where-Object entity_id -eq $id)[0].key
            $tokens["SOURCE_KEY_$label"]=$sourceKey; $tokens["SESSION_KEY_$label"]=@($discovery.sessions | Where-Object entity_id -eq $metadata[0])[0].key
            $identity = "'$label' AS fixture,_hs_robot_id AS robot,_hs_session_id AS session,_hs_recording_id AS recording,_hs_source_id AS source,_hs_source_sequence AS sequence,_hs_source_time_us AS time"
            $rawBranches += "SELECT $identity,$($x.column_name) AS speed,$($y.column_name) AS y FROM $($x.relation) WHERE _hs_source_id='$id'"
            $branches += "SELECT '$label' AS fixture,robot_key AS robot,session_key AS session,source_key AS source,source_time_us AS time,session_time_us AS session_time,{0} AS speed,{1} AS speed_origin_time,y,y_origin_time_us AS y_origin_time FROM {2} WHERE source_key='$($sourceKey.Replace("'","''"))'"
        }
        Assert-Check ($tokens.SESSION_A -ne $tokens.SESSION_B -and $tokens.SESSION_B -eq $tokens.SESSION_C) 'Fixture sessions are not distinct A / shared B-C'
        Assert-Check (@($sourceIds | Select-Object -Unique).Count -eq 3) 'Fixture sources are not distinct'
        $signal = (Invoke-Hawk (@('robot','signal','--robot',$robot,'create','--name','speed','--alias','speed_before','--alias','speed_after') + @($bindings | ForEach-Object { '--field'; $_ }))).data
        $names = @(Objects (Invoke-Hawk @('catalog','signal_names','--robot',$robot)).data)
        Assert-Check ($names.Count -eq 3) 'Shared-name discovery missing'
        $name = @($names | Where-Object column_name -eq 'speed')[0]
        $columns = @(@($name.column_name,$name.origin_time_column) | ForEach-Object { Quote-Identifier $_ }) + @($name.relation)
        $comparisonSql = (($branches | ForEach-Object { $_ -f $columns }) -join ' UNION ALL ') + ' ORDER BY fixture,time'
        $rawSql = ($rawBranches -join ' UNION ALL ') + ' ORDER BY fixture,sequence'
        $oracleText = Get-Content -Raw -LiteralPath (Join-Path $packagePath 'verification/comparison-expected.json')
        foreach ($key in $tokens.Keys) { $oracleText = $oracleText.Replace("@$key@",$tokens[$key]) }
        $expected = $oracleText | ConvertFrom-Json
        $raw = Query $rawSql 'raw-comparison'
        Assert-Check ((Json @($raw.columns.name)) -ceq (Json $expected.raw_columns)) 'Raw result columns changed'
        Assert-Rows $raw $expected.raw_rows 'raw'
        $before = Query $comparisonSql 'comparison'
        Assert-Check ((Json @($before.columns.name)) -ceq (Json $expected.columns)) 'Analytical result columns changed'
        Assert-Rows $before $expected.before_rows 'before'
        $request = @{session=$session;source=$target;field=$bindings[2];reference_source=$reference;reference_field=$bindings[1];proposal=@{method='manual_offset';offset_us=-100}}
        $requestPath = Join-Path $evidencePath 'request.json'
        [IO.File]::WriteAllText($requestPath,(Json $request),(New-Object Text.UTF8Encoding($false)))
        $staleReport = Join-Path $evidencePath 'stale-review.html'
        $preview = (Invoke-Hawk @('alignment-preview','--request',$requestPath,'--output',$staleReport)).data
        Assert-Check ($preview.offset_us -eq -100 -and $preview.digest -match '^[0-9a-f]{64}$' -and (Test-Path -LiteralPath $staleReport)) 'Invalid candidate report'
        Assert-Rows (Query $comparisonSql 'after-preview') $expected.before_rows 'preview changed rows'
        $null = Invoke-Hawk @('practice','--robot',$robot,'--session',$session,'--name','Reviewed session B')
        $refusal = Invoke-Hawk -Arguments @('alignment-apply','--artifact',$staleReport,'--digest',$preview.digest) -ExpectFailure
        Assert-Check ($refusal.error.code -eq 'stale_candidate') 'Stale candidate was not refused'
        Assert-Rows (Query $comparisonSql 'after-refusal') $expected.before_rows 'refusal changed rows'
        $report = Join-Path $evidencePath 'review.html'
        $preview = (Invoke-Hawk @('alignment-preview','--request',$requestPath,'--output',$report)).data
        Assert-Rows (Query $comparisonSql 'after-fresh-preview') $expected.before_rows 'fresh preview changed rows'
        $null = Invoke-Hawk @('alignment-apply','--artifact',$report,'--digest',$preview.digest)
        Assert-Rows (Query $comparisonSql 'comparison') $expected.after_rows 'applied'
        Assert-Rows (Query $rawSql 'raw-comparison') $expected.raw_rows 'raw after apply'
        foreach ($alias in @($names | Where-Object column_name -ne 'speed')) {
            $aliasColumns = @(@($alias.column_name,$alias.origin_time_column) | ForEach-Object { Quote-Identifier $_ }) + @($alias.relation)
            $aliasSql = (($branches | ForEach-Object { $_ -f $aliasColumns }) -join ' UNION ALL ') + ' ORDER BY fixture,time'
            Assert-Rows (Query $aliasSql "alias-$($alias.column_name)") $expected.after_rows 'alias equivalence'
        }
        # Regeneration advances source revision/publication bookkeeping; compare stable metadata.
        $recoverySql = @('SELECT * FROM catalog.signals ORDER BY id','SELECT * FROM catalog.signal_aliases ORDER BY signal_id,name','SELECT * FROM catalog.signal_fields ORDER BY signal_id,field_id','SELECT * FROM catalog.alignments ORDER BY source_id','SELECT id,robot_id,recording_id,sha256,byte_length,original_path FROM catalog.sources JOIN catalog.files USING(sha256) ORDER BY id',"SELECT * FROM lake.raw.robot_$robot ORDER BY _hs_source_id,_hs_source_sequence", "SELECT * FROM $($name.relation) ORDER BY source_key,source_time_us")
        $baseline = @()
        for ($i=0; $i -lt $recoverySql.Count; $i++) { $q=Query $recoverySql[$i] "recovery-$i"; $baseline += Json ([ordered]@{columns=$q.columns;rows=$q.rows}) }
        $originalHashes = @{}
        Get-ChildItem -LiteralPath (Join-Path $libraryPath 'originals') -File | ForEach-Object { $originalHashes[$_.Name]=(Get-FileHash -LiteralPath $_.FullName).Hash }
        $fixtureHashes = @{}
        foreach ($path in @($a,$b,$c)) { $fixtureHashes[[IO.Path]::GetFileName($path)]=(Get-FileHash -LiteralPath $path).Hash; Move-Item -LiteralPath $path -Destination "$path.unavailable" }
        function Assert-Recovery([string]$Stage) {
            Assert-Rows (Query $comparisonSql "$Stage-comparison") $expected.after_rows $Stage
            Assert-Rows (Query $rawSql "$Stage-raw") $expected.raw_rows $Stage
            for ($i=0; $i -lt $recoverySql.Count; $i++) { $q=Query $recoverySql[$i] "$Stage-recovery-$i"; Assert-Check ((Json ([ordered]@{columns=$q.columns;rows=$q.rows})) -ceq $baseline[$i]) "Recovery changed rows: $Stage/$i" }
            $actualHashes = @{}
            Get-ChildItem -LiteralPath (Join-Path $libraryPath 'originals') -File | ForEach-Object { $actualHashes[$_.Name]=(Get-FileHash -LiteralPath $_.FullName).Hash }
            Assert-Check ($actualHashes.Count -eq $originalHashes.Count) 'Original count changed'
            foreach ($key in $originalHashes.Keys) { Assert-Check ($actualHashes[$key] -ceq $originalHashes[$key]) "Original changed: $key" }
        }
        foreach ($source in $sourceIds) { $null = Invoke-Hawk @('regenerate','--source',$source) }
        Assert-Recovery 'regenerated'
        $backup = Join-Path $evidencePath 'backup'
        $null = Invoke-Hawk @('backup','--destination',$backup)
        $libraryPath = Join-Path $evidencePath 'restored-library'
        $null = Invoke-Hawk @('restore','--backup',$backup)
        Assert-Recovery 'restored'
        $runtime = (Invoke-Hawk @('runtime')).data
        [ordered]@{status='passed';utc=[DateTime]::UtcNow.ToString('o');scope='Agent-operated installed Windows CLI; synthetic semantic fixtures';operation_budget_seconds=30;maximum_seconds=($operations.seconds | Measure-Object -Maximum).Maximum;operations=$operations.Count;package_directory=$packagePath;packaging_source_revision=$manifest.packaging_source_revision;packaging_source_modified=$manifest.packaging_source_modified;package_manifest_sha256=(Get-FileHash -LiteralPath $manifestPath).Hash;executable_sha256=(Get-FileHash -LiteralPath $executablePath).Hash;fixture_sha256=$fixtureHashes;original_sha256=$originalHashes;runtime=$runtime;runtime_override='cleared';os=[Environment]::OSVersion.VersionString;native_human_acceptance='pending';network_isolation='not exercised';clean_host='not exercised';linux_macos_execution='not exercised'} | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath (Join-Path $evidencePath 'verification.json') -Encoding UTF8
        [ordered]@{status='pending';tester=$null;date=$null;package_manifest_sha256=(Get-FileHash -LiteralPath $manifestPath).Hash;os=$null;scaling=$null;results=@();library=$libraryPath;robot=$robot;sql=(Join-Path $evidencePath 'comparison.sql');raw_sql=(Join-Path $evidencePath 'raw-comparison.sql');report=$report;note='Open the restored library in the desktop app and compare the SQL results with the bundled comparison oracle. Record the tester, display scaling and results here.'} | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath (Join-Path $evidencePath 'native-acceptance.json') -Encoding UTF8
        Write-Output "Installed comparison verification passed. Evidence: $evidencePath"
    } finally { Pop-Location }
} finally {
    if ($null -eq $previousRuntime) { Remove-Item Env:HAWK_SCOPE_RUNTIME -ErrorAction SilentlyContinue }
    else { [Environment]::SetEnvironmentVariable('HAWK_SCOPE_RUNTIME',$previousRuntime) }
}
