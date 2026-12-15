# Embedded launcher helper. The only game identifier is the child process ID.
$game = Get-Process -Id ([int]$env:CL2_GAME_PID) -ErrorAction Stop
$cfg = Get-Content -LiteralPath $env:CL2_SETTINGS -Raw -Encoding UTF8 | ConvertFrom-Json
$m = $cfg.metrics
$pm = Get-Command PresentMon.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
if ($pm) {
    $arguments = '--process_id {0} --terminate_on_proc_exit --v1_metrics --no_console_stats --output_file "{1}"' -f $game.Id,$env:CL2_LOG
    $capture = Start-Process -FilePath $pm.Source -ArgumentList $arguments -PassThru -WindowStyle Hidden
}
if (!$cfg.overlay) { return }
Add-Type -AssemblyName PresentationFramework
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public class CoastWindow {
 [DllImport("user32.dll")] public static extern int GetWindowLong(IntPtr h,int i);
 [DllImport("user32.dll")] public static extern int SetWindowLong(IntPtr h,int i,int v);
 [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
 [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd,out Rect r);
 [StructLayout(LayoutKind.Sequential)] public struct Rect {public int x,y,right,bottom;}
}
'@
$w = New-Object Windows.Window
$w.WindowStyle='None'
$w.AllowsTransparency=$true
$w.ShowActivated=$false
$w.Focusable=$false
$w.ShowInTaskbar=$false
$w.Topmost=$true
$w.Background='#CE07161E'
$w.SizeToContent='WidthAndHeight'
$label=New-Object Windows.Controls.TextBlock
$label.Margin='12'
$label.Foreground='#89EACB'
$label.FontFamily='Consolas'
$label.FontSize=[math]::Min(32,[math]::Max(12,[int]$cfg.size))
$w.Content=$label
$hwnd=(New-Object Windows.Interop.WindowInteropHelper($w)).EnsureHandle()
[void][CoastWindow]::SetWindowLong($hwnd,-20,([CoastWindow]::GetWindowLong($hwnd,-20) -bor 0x08000020))
$reader=$null
$frames=New-Object 'System.Collections.Generic.Queue[double]'
$sum=0.0
$count=0
$api='--'
$dispatcher=$w.Dispatcher
try {
 while (!$game.HasExited) {
    $game.Refresh()
    if (!$reader -and (Test-Path -LiteralPath $env:CL2_LOG)) {
        try {
            $f=[IO.File]::Open($env:CL2_LOG,'Open','Read','ReadWrite,Delete')
            $reader=New-Object IO.StreamReader($f)
        } catch {}
    }
    if ($reader) {
        while ($null -ne ($line=$reader.ReadLine())) {
            $row=$line.Split(',')
            if (!$header) {
                $ms=[array]::IndexOf($row,'MsBetweenPresents')
                $rt=[array]::IndexOf($row,'Runtime')
                $header=($ms -ge 0)
                continue
            }
            $v=0.0
            if ([double]::TryParse($row[$ms],'Float',[cultureinfo]::InvariantCulture,[ref]$v) -and $v -gt 0 -and $v -lt 60000) {
                $frames.Enqueue($v)
                $sum+=$v
                $count++
                if ($rt -ge 0) { $api=$row[$rt] }
                if ($frames.Count -gt 600) { [void]$frames.Dequeue() }
            }
        }
    }
    $r=New-Object CoastWindow+Rect
    if ($game.MainWindowHandle -ne [IntPtr]::Zero -and [CoastWindow]::GetForegroundWindow() -eq $game.MainWindowHandle -and [CoastWindow]::GetWindowRect($game.MainWindowHandle,[ref]$r)) {
        $lines=@()
        if ($frames.Count) {
            $a=$frames.ToArray()
            $last=$a[-1]
            [array]::Sort($a)
            $n=[math]::Ceiling($a.Length/100)
            $slow=0.0
            for($i=1;$i -le $n;$i++) { $slow+=$a[-$i] }
            if ($m[0]) { $lines+=('FPS     {0:N0}' -f (1000/$last)) }
            if ($m[1]) { $lines+=('AVG     {0:N1}' -f (1000*$count/$sum)) }
            if ($m[2]) { $lines+=('1% LOW  {0:N1}' -f (1000*$n/$slow)) }
            if ($m[8]) { $lines+=('FRAME   {0:N2} ms' -f $last) }
        } elseif ($m[0] -or $m[1] -or $m[2] -or $m[8]) { $lines+='PresentMon: --' }
        if ($m[3]) {
            if (!$graphics -and $env:CL2_PLAYER_LOG) {
                $log=Get-Item -LiteralPath $env:CL2_PLAYER_LOG -ErrorAction SilentlyContinue
                if ($log -and $log.LastWriteTime -ge $game.StartTime -and !($log.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                    $intro=Get-Content -LiteralPath $log.FullName -TotalCount 160 -ErrorAction SilentlyContinue
                    foreach ($line in $intro) {
                        if ($line -match '^\s*(?:Version:\s*)?(Direct3D\s*1[12]|Vulkan|OpenGL(?: Core)?)\b') {
                            $graphics=$Matches[1]
                            break
                        }
                    }
                }
            }
            if ($graphics) { $lines+="API     $graphics" } else { $lines+="API     $api" }
        }
        if ($m[4]) {
            $cpu=Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'" -ErrorAction SilentlyContinue
            $lines+="CPU     $($cpu.PercentProcessorTime)%"
        }
        if ($m[5]) {
            $gpu=Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine -Filter "Name LIKE 'pid_$($game.Id)_%engtype_3D%'" -ErrorAction SilentlyContinue | Measure-Object UtilizationPercentage -Maximum
            $lines+="GPU 3D  $($gpu.Maximum)%"
        }
        if ($m[6]) { $lines+=('RAM     {0:N2} GiB' -f ($game.WorkingSet64/1GB)) }
        if ($m[7]) {
            $mem=Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory -Filter "Name LIKE 'pid_$($game.Id)_%'" -ErrorAction SilentlyContinue | Measure-Object DedicatedUsage -Sum
            if ($mem.Count) { $lines+=('VRAM    {0:N2} GiB' -f ($mem.Sum/1GB)) }
        }
        $label.Text=$lines -join [Environment]::NewLine
        $w.Show()
        $w.UpdateLayout()
        $scale=[Windows.PresentationSource]::FromVisual($w).CompositionTarget.TransformToDevice.M11
        $w.Left=if ($cfg.corner % 2) { $r.right/$scale-$w.ActualWidth-18 } else { $r.x/$scale+18 }
        $w.Top=if ($cfg.corner -ge 2) { $r.bottom/$scale-$w.ActualHeight-18 } else { $r.y/$scale+36 }
    } else { $w.Hide() }
    $dispatcher.Invoke([action]{},[Windows.Threading.DispatcherPriority]::Background)
    Start-Sleep -Milliseconds 650
 }
} finally {
 if ($reader) { $reader.Dispose() }
 $w.Close()
}
