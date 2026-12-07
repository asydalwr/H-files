# Native Windows regression for caption hit testing. UIA only locates the
# buttons; the test moves the real pointer and presses/releases the mouse.
[CmdletBinding(PositionalBinding = $false)]
param([string] $Binary = 'target\debug\hay.exe')
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path -LiteralPath $Binary).Path
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Threading;
public static class CaptionSmoke {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);
    [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hwnd, int cmd);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll", SetLastError=true)] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] private static extern void mouse_event(uint flags, uint dx, uint dy, uint data, IntPtr extra);
    [DllImport("user32.dll")] private static extern void keybd_event(byte vk, byte scan, uint flags, IntPtr extra);
    [DllImport("user32.dll", SetLastError=true)] private static extern IntPtr SendMessageTimeout(
        IntPtr hwnd, uint msg, UIntPtr wparam, IntPtr lparam, uint flags, uint timeout, out UIntPtr result);
    public static void Front(IntPtr hwnd) {
        keybd_event(0x12, 0, 0, IntPtr.Zero);
        keybd_event(0x12, 0, 2, IntPtr.Zero);
        SetForegroundWindow(hwnd);
    }
    public static int Hit(IntPtr hwnd, int x, int y) {
        var point = new IntPtr((x & 65535) | (y << 16));
        UIntPtr result;
        if (SendMessageTimeout(hwnd, 0x84, UIntPtr.Zero, point, 2, 1000, out result) == IntPtr.Zero)
            throw new InvalidOperationException("WM_NCHITTEST timed out");
        return unchecked((int)result.ToUInt64());
    }
    public static void Click() {
        mouse_event(2, 0, 0, 0, IntPtr.Zero);
        Thread.Sleep(55);
        mouse_event(4, 0, 0, 0, IntPtr.Zero);
    }
}
'@
[CaptionSmoke]::SetProcessDPIAware() | Out-Null

function Arabic([string] $codes) {
    -join ($codes.Split(' ') | ForEach-Object { [char][Convert]::ToInt32($_, 16) })
}
$names = @{
    en = @{ Min = 'Minimize'; Max = 'Maximize'; Restore = 'Restore'; Close = 'Close window' }
    ar = @{ Min = (Arabic '62a 635 63a 64a 631'); Max = (Arabic '62a 643 628 64a 631')
            Restore = (Arabic '627 633 62a 639 627 62f 629'); Close = (Arabic '625 63a 644 627 642 20 627 644 646 627 641 630 629') }
}
$hitCodes = @{ Min = 8; Max = 9; Restore = 9; Close = 20 }
function Wait-State([scriptblock] $Predicate, [string] $Description, [int] $Seconds = 8) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        if (& $Predicate) { return }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Timed out: $Description"
}
function Get-CaptionButton([IntPtr] $Hwnd, [string] $Label) {
    $prop = [System.Windows.Automation.AutomationElement]::NameProperty
    $cond = [System.Windows.Automation.PropertyCondition]::new($prop, [object]$Label)
    $root = [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd)
    $scope = [System.Windows.Automation.TreeScope]::Descendants
    $root.FindFirst($scope, $cond)
}
function Click-Caption([IntPtr] $Hwnd, [string] $Language, [string] $Action) {
    $label = $names[$Language][$Action]
    Wait-State { $null -ne (Get-CaptionButton $Hwnd $label) } "caption button $Language/$Action"
    $button = Get-CaptionButton $Hwnd $label
    $box = $button.Current.BoundingRectangle
    if ($box.IsEmpty -or $box.Width -lt 10 -or $box.Height -lt 10) { throw "Invalid caption bounds: $Language/$Action $box" }
    $x = [int]($box.X + $box.Width / 2)
    $y = [int]($box.Y + $box.Height / 2)
    if ([CaptionSmoke]::GetForegroundWindow() -ne $Hwnd) { throw "Input focus left the test window before $Action" }
    if (-not [CaptionSmoke]::SetCursorPos($x, $y)) { throw 'SetCursorPos failed' }
    Start-Sleep -Milliseconds 165
    $hit = [CaptionSmoke]::Hit($Hwnd, $x, $y)
    Write-Host "$Language/$Action at ($x,$y): WM_NCHITTEST=$hit, expected=$($hitCodes[$Action])"
    if ($hit -ne $hitCodes[$Action]) { throw "Wrong native hit target: $Language/$Action (got $hit)" }
    [CaptionSmoke]::Click()
}

$previous = @{}
foreach ($n in 'HAY_LANG','APPDATA','LOCALAPPDATA','HAY_NO_FOLDER_HANDLER','HAY_UNINSTALL_SANDBOX','HAY_NO_TRAY') {
    $previous[$n] = [Environment]::GetEnvironmentVariable($n)
}
$rootTemp = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }
$testRoot = Join-Path $rootTemp ('hfiles-caption-' + [Guid]::NewGuid().ToString('N'))
try {
    foreach ($state in @(
        @{ Case = 'arabic-expanded'; Lang = 'ar'; Collapsed = $false; Folder = $true },
        @{ Case = 'arabic-collapsed'; Lang = 'ar'; Collapsed = $true; Folder = $false },
        @{ Case = 'english-expanded'; Lang = 'en'; Collapsed = $false; Folder = $true }
    )) {
        $profile = Join-Path $testRoot $state.Case
        $roaming = Join-Path $profile 'Roaming'
        $local = Join-Path $profile 'Local'
        $config = Join-Path $roaming 'H-files'
        $folder = Join-Path $profile 'Sample Folder'
        New-Item -ItemType Directory -Force $config, $local, $folder | Out-Null
        $settings = @{
            language = $state.Lang; sidebar_collapsed = $state.Collapsed; sidebar_width = 200
            whats_new_auto = $false; keep_running = $false; update_auto = $false
            open_folders_in_hay = $false; welcome_seen = $true; theme = 'light'
            start_location = 'home_page'
            window = @{ x = 60; y = 60; width = 960; height = 640; maximized = $false }
        }
        [IO.File]::WriteAllText((Join-Path $config 'settings.json'), ($settings | ConvertTo-Json -Depth 4))
        $env:APPDATA = $roaming; $env:LOCALAPPDATA = $local; $env:HAY_LANG = $state.Lang
        $env:HAY_NO_FOLDER_HANDLER = '1'; $env:HAY_UNINSTALL_SANDBOX = '1'; $env:HAY_NO_TRAY = '1'
        $p = if ($state.Folder) { Start-Process $exe -ArgumentList ('"' + $folder + '"') -PassThru }
             else { Start-Process $exe -PassThru }
        try {
            Wait-State { $p.Refresh(); $p.MainWindowHandle -ne [IntPtr]::Zero } "window for $($state.Case)" 60
            $h = $p.MainWindowHandle
            [CaptionSmoke]::Front($h)
            Wait-State { [CaptionSmoke]::GetForegroundWindow() -eq $h } "foreground for $($state.Case)"
            if ([CaptionSmoke]::IsZoomed($h) -or [CaptionSmoke]::IsIconic($h)) { throw 'Expected a restored window on launch' }

            # Validate placement as well as behavior, without relying on hard-coded coordinates.
            Wait-State { $null -ne (Get-CaptionButton $h $names[$state.Lang].Close) } 'Close button discovered'
            $close = (Get-CaptionButton $h $names[$state.Lang].Close).Current.BoundingRectangle
            $rect = New-Object CaptionSmoke+RECT
            if (-not [CaptionSmoke]::GetWindowRect($h, [ref]$rect)) { throw 'GetWindowRect failed' }
            $scale = [CaptionSmoke]::GetDpiForWindow($h) / 96.0
            if ($rect.Right - $close.Right -gt 48 * $scale -or $close.Top - $rect.Top -gt 48 * $scale) {
                throw "Close button is not at the physical upper-right edge: $($state.Case)"
            }

            Click-Caption $h $state.Lang 'Max'
            Wait-State { [CaptionSmoke]::IsZoomed($h) } "maximize by click: $($state.Case)"
            Click-Caption $h $state.Lang 'Restore'
            Wait-State { -not [CaptionSmoke]::IsZoomed($h) } "restore by click: $($state.Case)"
            Click-Caption $h $state.Lang 'Min'
            Wait-State { [CaptionSmoke]::IsIconic($h) } "minimize by click: $($state.Case)"
            [CaptionSmoke]::ShowWindow($h, 9) | Out-Null # Setup for the next click, not a tested action.
            [CaptionSmoke]::Front($h)
            Wait-State { -not [CaptionSmoke]::IsIconic($h) -and [CaptionSmoke]::GetForegroundWindow() -eq $h } 'window restored and focused'
            Click-Caption $h $state.Lang 'Close'
            Wait-State { -not [CaptionSmoke]::IsWindow($h) } "close by click: $($state.Case)"
            Write-Host "PASS $($state.Case): maximize, restore, minimize, and close by physical mouse click."
        } finally {
            if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
        }
    }
} finally {
    foreach ($n in $previous.Keys) { [Environment]::SetEnvironmentVariable($n, $previous[$n]) }
    Remove-Item -LiteralPath $testRoot -Recurse -Force -ErrorAction SilentlyContinue
}
