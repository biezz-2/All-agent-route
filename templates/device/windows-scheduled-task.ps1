# Autostart host upstream saat logon. Sesuaikan path program Anda.
# Token dibaca program dari token.txt gitignored di samping exe.
$action = New-ScheduledTaskAction -Execute "C:\path\to\my-mcp.exe" -WorkingDirectory "C:\path\to"
$trigger = New-ScheduledTaskTrigger -AtLogOn
Register-ScheduledTask -TaskName "MyDevice-MCP" -Action $action -Trigger $trigger -Description "Host upstream MCP untuk OmniGate"
Start-ScheduledTask -TaskName "MyDevice-MCP"
