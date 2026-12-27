<#
.SYNOPSIS
    How much processor time and memory a program takes, measured the way the numbers in VDEE's README were.
.DESCRIPTION
    Windows counts the processor cycles of every process. This reads the counters twice and says how much of ONE core
    was used in between, for all processes of that name together. Task Manager divides by the number of threads, which
    makes the same work look smaller on a bigger processor; that number is shown as well.
    It works for every program, so you can put VDEE next to whatever you use now.
.EXAMPLE
    .\tools\cost.ps1 vdee
.EXAMPLE
    .\tools\cost.ps1 vdee, obs64 -Seconds 20 -Rounds 5
#>
param(
    [Parameter(Mandatory)] [string[]] $Name,
    [int] $Seconds = 10,
    [int] $Rounds = 3
)

Add-Type -Namespace Win -Name Cycles -MemberDefinition @'
[DllImport("kernel32")] public static extern IntPtr OpenProcess(uint access, bool inherit, int id);
[DllImport("kernel32")] public static extern bool QueryProcessCycleTime(IntPtr process, out ulong cycles);
[DllImport("kernel32")] public static extern bool CloseHandle(IntPtr handle);
'@

function Get-Cycles([string] $program) {
    [double] $sum = 0
    foreach ($p in Get-Process -Name $program -ErrorAction SilentlyContinue) {
        $handle = [Win.Cycles]::OpenProcess(0x1000, $false, $p.Id) # may ask for times, nothing else
        if ($handle -eq [IntPtr]::Zero) { continue }
        [uint64] $cycles = 0
        if ([Win.Cycles]::QueryProcessCycleTime($handle, [ref] $cycles)) { $sum += $cycles }
        [void] [Win.Cycles]::CloseHandle($handle)
    }
    $sum
}

# The counter runs at the same speed all the time, however fast the core is at that moment.
$perSecond = 1e6 * (Get-ItemPropertyValue 'HKLM:\HARDWARE\DESCRIPTION\System\CentralProcessor\0' '~MHz')
$threads = [Environment]::ProcessorCount

foreach ($program in $Name) {
    if (-not (Get-Process -Name $program -ErrorAction SilentlyContinue)) { Write-Warning "$program is not running"; continue }
    $shares = foreach ($round in 1..$Rounds) {
        $before = Get-Cycles $program
        $clock = [Diagnostics.Stopwatch]::StartNew()
        Start-Sleep -Seconds $Seconds
        100 * ((Get-Cycles $program) - $before) / $perSecond / $clock.Elapsed.TotalSeconds
    }
    $mean = ($shares | Measure-Object -Average).Average
    # In use, as Task Manager shows it, and promised: what Windows keeps ready for the program, used or not.
    $all = Get-Process -Name $program -ErrorAction SilentlyContinue
    $used = (Get-CimInstance Win32_PerfRawData_PerfProc_Process | Where-Object IDProcess -In $all.Id | Measure-Object WorkingSetPrivate -Sum).Sum
    $promised = ($all | Measure-Object PrivateMemorySize64 -Sum).Sum / 1MB
    [pscustomobject] @{
        Program         = $program
        '% of one core' = '{0:0.000} ({1:0.000} to {2:0.000})' -f $mean, ($shares | Measure-Object -Minimum).Minimum, ($shares | Measure-Object -Maximum).Maximum
        'Task Manager'  = '{0:0.000} %' -f ($mean / $threads)
        'Memory (MB)'   = '{0} (promised {1:0.0})' -f $(if ($used) { '{0:0.0}' -f ($used / 1MB) } else { 'unknown' }), $promised
    }
}
