# Temporary: prints how tx and the tools around it behave on Windows. Touches
# only local drives.
$ErrorActionPreference = 'Continue'
$PSNativeCommandUseErrorActionPreference = $false
[Console]::OutputEncoding = [Text.UTF8Encoding]::new()
$tx = (Resolve-Path 'target\debug\tx.exe').Path
$bash = 'C:\Program Files\Git\bin\bash.exe'
$base = 'C:\txprobe'
$env:TX_NOW = '2026-12-14T00:00:00Z'

function Section($name) { "`n===== $name =====" }
function T {
    "`n>>> [$((Get-Location).Path)] tx $($args -join ' ')"
    $sw = [Diagnostics.Stopwatch]::StartNew()
    & $tx @args 2>&1 | ForEach-Object { "$_" }
    "--- exit $LASTEXITCODE, $($sw.ElapsedMilliseconds) ms"
}

Section 'machine'
[Environment]::OSVersion.VersionString
"pwsh $($PSVersionTable.PSVersion); USERPROFILE=$env:USERPROFILE HOME=$env:HOME TEMP=$env:TEMP"
"workspace $PWD; drives: $((Get-PSDrive -PSProvider FileSystem).Root -join ' ')"
"autocrlf: $(git config --get core.autocrlf); help.txt: $(git ls-files --eol src/cli/help.txt)"

Section 'PowerShell parameters, 5.1 then 7'
$dump = @'
foreach ($c in 'Get-Content','Select-String','Select-Object','Set-Location','Push-Location') {
  $p = (Get-Command $c).Parameters.Values | Sort-Object Name | ForEach-Object {
    $n = $_.Name; if ($_.Aliases) { $n += '(' + ($_.Aliases -join ',') + ')' }
    if ($_.ParameterType.Name -eq 'SwitchParameter') { $n += '*' }; $n }
  "$c : $($p -join ' ')" }
Get-Alias gc,cat,type,sls,select,sl,cd,chdir,pushd,popd -ErrorAction SilentlyContinue |
  ForEach-Object { "$($_.Name) = $($_.Definition)" }
Set-Content "$env:TEMP\five.txt" (1..5)
$f = "$env:TEMP\five.txt"
"Tail:3       " + ((gc $f -Tail:3) -join ',')
"Tot 2        " + ((gc -Tot 2 $f) -join ',')
"First 2      " + ((gc $f -First 2) -join ',')
"Skip1 First2 " + ((gc $f | select -Skip 1 -First 2) -join ',')
"Last 2       " + ((gc $f | select -Last 2) -join ',')
"two files    " + ((gc $f, $f -TotalCount 1) -join ',')
"quote        " + 'it''s' + " " + "a`tb".Length
'@
$file = "$env:TEMP\dump.ps1"
Set-Content $file $dump
powershell.exe -NoProfile -ExecutionPolicy Bypass -File $file
pwsh -NoProfile -File $file

Section 'fixture'
$app = "$base\Work\App"
New-Item -ItemType Directory -Force $app, "$base\Work\Long Folder Name", "$base\projects" | Out-Null
Set-Content "$app\a.txt" 'x'
subst Z: "$base\Work"
New-Item -ItemType Junction "$base\Link" -Target "$base\Work" | Out-Null
$short = (New-Object -ComObject Scripting.FileSystemObject).GetFolder("$base\Work\Long Folder Name").ShortPath
"subst: $(subst); short name: $short"

function Session($folder, $name, $cwd) {
    $at = '2026-12-10T07:00:0'
    $use = { param($id, $tool, $in) @{ type = 'assistant'; timestamp = "${at}1Z"; cwd = $cwd; message = @{ role = 'assistant'; id = "m$id"; content = @(@{ type = 'tool_use'; id = $id; name = $tool; input = $in }) } } }
    $lines = @(
        @{ type = 'user'; timestamp = "${at}0Z"; cwd = $cwd; message = @{ role = 'user'; content = "hello café $name" } }
        (& $use 't1' 'Read' @{ file_path = "$cwd\src\r.rs"; offset = 5; limit = 10 })
        (& $use 't2' 'PowerShell' @{ command = 'Get-Content C:\txprobe\Work\App\a.txt | Select-Object -Skip 2 -First 3; gc .\b.txt -Tail 4; sls foo a.txt, nul, .\sub' })
        (& $use 't3' 'Bash' @{ command = 'cat /c/txprobe/Work/App/a.txt; grep x a.txt nul con.txt; head -3 "C:\txprobe\q.txt"; cat /tmp/z' })
        (& $use 't4' 'Read' @{ file_path = '/c/txprobe/Work/App/msys.rs' })
    ) | ForEach-Object { $_ | ConvertTo-Json -Depth 9 -Compress }
    New-Item -ItemType Directory -Force "$base\projects\$folder" | Out-Null
    [IO.File]::WriteAllText("$base\projects\$folder\$name.jsonl", ($lines -join "`n") + "`n")
}
Session 'C--txprobe-Work-App' 'onC' 'C:\txprobe\Work\App'
Session 'C--txprobe-Work-App' 'lower' 'c:\txprobe\work\app'
Session 'D--txprobe-Work-App' 'onD' 'D:\txprobe\Work\App'
Session 'Z--App' 'onZ' 'Z:\App'
Session 'C--txprobe-Work-Long-Folder-Name' 'long' 'C:\txprobe\Work\Long Folder Name'
Session 'renamed' 'override' 'C:\txprobe\Work\App'
$env:TX_ROOT = "$base\projects"

Section 'node: what Claude Code would record and use as home'
Push-Location Z:\App
node -e "const f=require('fs');console.log({cwd:process.cwd(),js:f.realpathSync(process.cwd()),native:f.realpathSync.native(process.cwd()),home:require('os').homedir()})"
Pop-Location
Push-Location "$base\Link\App"
node -e "const f=require('fs');console.log({cwd:process.cwd(),js:f.realpathSync(process.cwd()),native:f.realpathSync.native(process.cwd())})"
Pop-Location

Section 'files'
T files
Section '--cwd: want onC lower override (and onZ when typed through Z:)'
foreach ($g in $app, 'c:\TXPROBE\work\app', 'C:/txprobe/Work/App', "$app\", 'Z:\App', "$base\Link\App") { T files --cwd $g }
Section '--cwd: want onD only, then every C: session, then long, then long'
T files --cwd 'D:\txprobe\Work\App'
T files --cwd 'C:\txprobe\*'
T files --cwd $short
T files --cwd 'C:\txprobe\Work\Long*'
T files --cwd App
T files --exclude-cwd $app
Section '--cwd relative, from C: and from Z: and with a rooted path'
Push-Location $app; T files --cwd .; T files --cwd ..; T files --cwd '\txprobe\Work\App'; Pop-Location
Push-Location Z:\App; T files --cwd .; T files --cwd '.\*'; Pop-Location
Section 'bad paths: want exit 2 or no match, no hang'
T files --cwd 'C:App'
T files --cwd 'Q:\none'
T files --root nul
T files --root 'C:\txprobe\projects\Z--App\onZ.jsonl'

Section 'content'
T heard café --tsv
T reads -s onC --tsv
T reads 'C:\txprobe\**\*.TXT' -s onC --tsv
T stats --by file -n 0
T ran '' -s onC --tool Bash --tsv
T cite 'onC.jsonl:1'
T cite 'C--txprobe-Work-App\onC.jsonl:1'

Section 'home: USERPROFILE wins, HOME does not count'
$root = $env:TX_ROOT; $profileWas = $env:USERPROFILE; $homeWas = $env:HOME
Remove-Item Env:TX_ROOT
New-Item -ItemType Directory -Force "$base\home\.claude" | Out-Null
Copy-Item -Recurse "$base\projects" "$base\home\.claude\projects"
$env:USERPROFILE = "$base\home"; $env:HOME = 'C:\nowhere'
T files -s onC
T files --root '~\.claude' -s onC
$env:USERPROFILE = $profileWas; $env:HOME = $homeWas; $env:TX_ROOT = $root

Section 'output bytes'
$help = & $bash -c "'$($tx -replace '\\','/')' -h | tr -cd '\r' | wc -c"
"CR bytes in -h: $help"
& $bash -c "'$($tx -replace '\\','/')' heard café -s onC --tsv | od -c | sed -n '1,8p'"

Section 'Git Bash arguments'
$unix = $tx -replace '\\', '/'
foreach ($c in "--cwd /c/txprobe/Work/App", "--cwd '/c/txprobe/*'", "--cwd 'C:\txprobe\Work\App'") {
    "`n>>> bash: tx files $c"
    & $bash -c "'$unix' files $c; echo exit `$?" 2>&1 | ForEach-Object { "$_" }
}

Section 'closed pipe: want one line, no error, status 0'
$big = 1..40000 | ForEach-Object { '{"type":"user","timestamp":"2026-12-10T07:00:00Z","message":{"role":"user","content":"line ' + $_ + '"}}' }
[IO.File]::WriteAllText("$base\big.jsonl", ($big -join "`n") + "`n")
& $bash -c "'$unix' heard line -n 0 --tsv --root C:/txprobe/big.jsonl | head -1; echo status `${PIPESTATUS[0]}" 2>&1 | ForEach-Object { "$_" }
& $tx heard line -n 0 --tsv --root "$base\big.jsonl" | Select-Object -First 1
"pwsh exit $LASTEXITCODE"

subst Z: /D
exit 0
