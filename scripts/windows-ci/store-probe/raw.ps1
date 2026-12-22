# Runs inside the package context: ordinary file calls on fixture caches only.
param([string] $local, [string] $userHome, [string] $result)
$ErrorActionPreference = 'Continue'
Add-Type @'
using System; using System.IO; using System.Runtime.InteropServices; using System.Text; using Microsoft.Win32.SafeHandles;
public static class Raw {
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern int GetCurrentPackageFullName(ref int n, StringBuilder s);
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)] static extern SafeFileHandle CreateFileW(string p, uint a, uint s, IntPtr x, uint d, uint f, IntPtr t);
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)] static extern uint GetFinalPathNameByHandleW(SafeFileHandle h, StringBuilder s, uint n, uint f);
  [StructLayout(LayoutKind.Sequential)] struct US { public ushort Length, Max; public IntPtr Buffer; }
  [StructLayout(LayoutKind.Sequential)] struct OA { public int Length; public IntPtr Root; public IntPtr Name; public uint Attributes; public IntPtr Sd, Qos; }
  [DllImport("ntdll.dll")] static extern int NtCreateFile(out IntPtr h, uint access, ref OA oa, IntPtr[] iosb, IntPtr alloc, uint attr, uint share, uint disp, uint opts, IntPtr ea, uint len);
  public static string Package() { int n = 512; var s = new StringBuilder(n); int r = GetCurrentPackageFullName(ref n, s); return r == 0 ? s.ToString() : "none " + r; }
  static SafeFileHandle Dir(string p) { return CreateFileW(p, 0x1 | 0x20 | 0x80 | 0x100000, 3, IntPtr.Zero, 3, 0x02200000, IntPtr.Zero); }
  public static string Final(string p) { using (var h = Dir(p)) { if (h.IsInvalid) return "open error " + Marshal.GetLastWin32Error(); var s = new StringBuilder(1024); GetFinalPathNameByHandleW(h, s, 1024, 0); return s.ToString(); } }
  // The cleaner's own way in: each name opened relative to its parent handle, reparsing refused.
  public static string Walk(string path) {
    var parts = path.Split('\\'); var log = new StringBuilder();
    var root = Dir(@"\\?\" + parts[0] + "\\"); IntPtr parent = root.DangerousGetHandle();
    for (int i = 1; i < parts.Length; i++) {
      var us = new US(); us.Buffer = Marshal.StringToHGlobalUni(parts[i]); us.Length = us.Max = (ushort)(parts[i].Length * 2);
      IntPtr pus = Marshal.AllocHGlobal(Marshal.SizeOf(us)); Marshal.StructureToPtr(us, pus, false);
      var oa = new OA(); oa.Length = Marshal.SizeOf(oa); oa.Root = parent; oa.Name = pus; oa.Attributes = 0x1000 | 0x40;
      IntPtr h; int st = NtCreateFile(out h, 0x1 | 0x20 | 0x80 | 0x100000, ref oa, new IntPtr[2], IntPtr.Zero, 0, 3, 1, 0x00400000 | 0x00200000 | 0x20, IntPtr.Zero, 0);
      log.Append(parts[i] + "=" + (st == 0 ? "ok" : "0x" + st.ToString("X8")) + " ");
      if (st != 0) break; parent = h;
    }
    return log.ToString();
  }
}
'@
$lines = @("package: $([Raw]::Package())")
foreach ($p in (Join-Path $local 'ms-playwright\nested'), (Join-Path $userHome '.bun\install\cache')) {
    $lines += "final path: $([Raw]::Final($p))"
    $lines += "handle by handle: $([Raw]::Walk($p))"
}
foreach ($p in (Join-Path $local 'npm-cache\_npx'), (Join-Path $local 'ms-playwright'), (Join-Path $userHome '.bun\install\cache')) {
    Remove-Item -LiteralPath $p -Recurse -Force -ErrorVariable problem 2>$null
    $lines += "delete $(Split-Path $p -Leaf): still visible inside=$(Test-Path -LiteralPath $p) $problem"
}
New-Item -ItemType Directory -Force (Join-Path $local 'ccs-new-from-package') | Out-Null
Set-Content (Join-Path $local 'ccs-new-from-package\new.txt') 'new'
$lines += "created new.txt: visible inside=$(Test-Path (Join-Path $local 'ccs-new-from-package\new.txt'))"
Set-Content -LiteralPath $result $lines
Set-Content -LiteralPath "$result.done" 'done'
