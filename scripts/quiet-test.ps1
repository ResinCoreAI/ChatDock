# Runs a program on a hidden Windows desktop (nothing it shows can reach the user's screen or
# take the foreground from a game), at below-normal priority, and waits for it to end.
param([Parameter(Mandatory)][string]$Exe, [string[]]$ArgList = @(), [int]$TimeoutSec = 600)
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class HiddenDesk {
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  public struct STARTUPINFO { public int cb; public string lpReserved; public string lpDesktop; public string lpTitle;
    public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags; public short wShowWindow, cbReserved2;
    public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError; }
  [StructLayout(LayoutKind.Sequential)]
  public struct PROCESS_INFORMATION { public IntPtr hProcess, hThread; public int dwProcessId, dwThreadId; }
  [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  public static extern IntPtr CreateDesktop(string name, IntPtr dev, IntPtr mode, int flags, uint access, IntPtr sa);
  [DllImport("user32.dll", SetLastError = true)] public static extern bool CloseDesktop(IntPtr h);
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  public static extern bool CreateProcess(string app, string cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr env, string dir, ref STARTUPINFO si, out PROCESS_INFORMATION pi);
  [DllImport("kernel32.dll")] public static extern uint WaitForSingleObject(IntPtr h, uint ms);
  [DllImport("kernel32.dll")] public static extern bool GetExitCodeProcess(IntPtr h, out uint code);
  [DllImport("kernel32.dll")] public static extern bool CloseHandle(IntPtr h);
  [DllImport("kernel32.dll")] public static extern bool TerminateProcess(IntPtr h, uint code);
}
'@
$name = 'ChatDockQuietTest'
$desk = [HiddenDesk]::CreateDesktop($name, [IntPtr]::Zero, [IntPtr]::Zero, 0, 0x10000000, [IntPtr]::Zero)
if ($desk -eq [IntPtr]::Zero) { throw "CreateDesktop failed: $([Runtime.InteropServices.Marshal]::GetLastWin32Error())" }
$si = New-Object HiddenDesk+STARTUPINFO
$si.cb = [Runtime.InteropServices.Marshal]::SizeOf($si)
$si.lpDesktop = "WinSta0\$name"
$si.dwFlags = 0x100  # STARTF_USESTDHANDLES with no handles: its log echo goes nowhere (a closed pipe would stop it)
$pi = New-Object HiddenDesk+PROCESS_INFORMATION
# --silent: no chime is ever played and the self-test never moves the real mouse pointer
if ($ArgList -notcontains '--silent') { $ArgList = @($ArgList) + '--silent' }
$cmd = '"' + $Exe + '" ' + (($ArgList | ForEach-Object { '"' + $_ + '"' }) -join ' ')
$BELOW_NORMAL = 0x00004000 -bor 0x00000008  # below-normal priority, no console
if (-not [HiddenDesk]::CreateProcess($Exe, $cmd, [IntPtr]::Zero, [IntPtr]::Zero, $false, $BELOW_NORMAL, [IntPtr]::Zero, (Split-Path $Exe), [ref]$si, [ref]$pi)) {
  [HiddenDesk]::CloseDesktop($desk) | Out-Null
  throw "CreateProcess failed: $([Runtime.InteropServices.Marshal]::GetLastWin32Error())"
}
"started pid $($pi.dwProcessId) on hidden desktop $name"
$r = [HiddenDesk]::WaitForSingleObject($pi.hProcess, [uint32]($TimeoutSec * 1000))
if ($r -ne 0) { [HiddenDesk]::TerminateProcess($pi.hProcess, 1) | Out-Null; "timed out after $TimeoutSec s: stopped" }
$code = 0; [HiddenDesk]::GetExitCodeProcess($pi.hProcess, [ref]$code) | Out-Null
"exit code $code"
[HiddenDesk]::CloseHandle($pi.hProcess) | Out-Null; [HiddenDesk]::CloseHandle($pi.hThread) | Out-Null
Start-Sleep -Seconds 2
[HiddenDesk]::CloseDesktop($desk) | Out-Null
