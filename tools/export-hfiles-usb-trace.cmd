@echo off
setlocal DisableDelayedExpansion
set "HFILES_TRACE_DIR=%~dp0"
powershell.exe -NoLogo -NoProfile -NonInteractive -Command "$ErrorActionPreference='Stop'; $d=$env:HFILES_TRACE_DIR; $log=Join-Path $d 'data\hay.log'; if(-not (Test-Path -LiteralPath $log -PathType Leaf)){Write-Host 'No H-Files log yet. Open the portable EXE first.'; exit 2}; $rx='^\[[^\]\r\n]*\bINFO +hay_remote::wpd_host\] USB worker (?<worker>[0-9]{1,20}): WPD (?<stage>open|enumerator|first batch|delete|close|shutdown) (?<state>start|done|failed)(?: (?<code>0x[0-9a-f]{8}) (?<ms>[0-9]{1,12})ms)?$'; $rows=@(Get-Content -LiteralPath $log | ForEach-Object {if($_ -cmatch $rx){('{0} {1} {2} {3} {4}' -f $Matches.worker,$Matches.stage,$Matches.state,$Matches.code,$Matches.ms).TrimEnd()}}); if($rows.Count -eq 0){Write-Host 'No USB stage markers yet.'; exit 3}; $out=Join-Path $d 'H-Files-USB-trace.txt'; Set-Content -LiteralPath $out -Value $rows -Encoding ASCII; Write-Host 'Saved H-Files-USB-trace.txt beside this tool.'"
set "HFILES_TRACE_EXIT=%ERRORLEVEL%"
if not "%~1"=="/quiet" pause
exit /b %HFILES_TRACE_EXIT%
