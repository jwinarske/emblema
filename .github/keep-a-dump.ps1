# Runs a program and keeps a dump of it if it dies of an unhandled exception.
#
# Cargo's runner for the Windows tests (#551): `keep-a-dump.ps1 program args`.
# ProcDump is attached beside the program, not put in front of it, so the
# program writes to this console and its exit code is the one given back.
# Windows Error Reporting's own `LocalDumps` writes nothing on the hosted
# runner, not even for a program that only aborts.
$program, $rest = $args
$start = [System.Diagnostics.ProcessStartInfo]::new($program)
$start.UseShellExecute = $false
foreach ($arg in $rest) { $start.ArgumentList.Add($arg) }
$running = [System.Diagnostics.Process]::Start($start)
$watch = $null
if ($env:PROCDUMP -and (Test-Path $env:PROCDUMP)) {
  $watch = [System.Diagnostics.ProcessStartInfo]::new($env:PROCDUMP)
  $watch.UseShellExecute = $false
  # Its banner, for every program, would bury the log.
  $watch.RedirectStandardOutput = $true
  $watch.RedirectStandardError = $true
  # -mm: every thread's stack and the modules. The debugger on the runner
  # cannot open one made with -mp.
  foreach ($arg in '-accepteula', '-mm', '-e', "$($running.Id)", $env:DUMPS) { $watch.ArgumentList.Add($arg) }
  $watch = [System.Diagnostics.Process]::Start($watch)
  # Read, so that a full pipe does not hold it.
  $said = $watch.StandardOutput.ReadToEndAsync()
  $null = $watch.StandardError.ReadToEndAsync()
}
$running.WaitForExit()
if ($watch) {
  if (-not $watch.WaitForExit(60000)) { $watch.Kill() }
  # What it did, without its banner; it writes two bytes a character.
  if ($running.ExitCode -lt 0) {
    $said.Result -replace "`0", '' -split "`r?`n" | Where-Object { $_ -match '^\[\d' } |
      ForEach-Object { [Console]::Error.WriteLine($_) }
  }
}
exit $running.ExitCode
