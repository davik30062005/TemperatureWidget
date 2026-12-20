param([string]$OutDir)
Add-Type -AssemblyName System.Drawing
# Vẽ icon: nền xanh đêm bo tròn + vòng tiến trình xanh/vàng + nhiệt kế trắng
function New-IconPng([int]$n) {
    $b = New-Object Drawing.Bitmap $n, $n
    $g = [Drawing.Graphics]::FromImage($b)
    $g.SmoothingMode = 'AntiAlias'
    $g.Clear([Drawing.Color]::Transparent)
    $r = [single]($n * 0.22)
    $path = New-Object Drawing.Drawing2D.GraphicsPath
    $s = [single]$n
    $path.AddArc(0, 0, 2*$r, 2*$r, 180, 90); $path.AddArc($s-2*$r-1, 0, 2*$r, 2*$r, 270, 90)
    $path.AddArc($s-2*$r-1, $s-2*$r-1, 2*$r, 2*$r, 0, 90); $path.AddArc(0, $s-2*$r-1, 2*$r, 2*$r, 90, 90); $path.CloseFigure()
    $bg = New-Object Drawing.Drawing2D.LinearGradientBrush ([Drawing.PointF]::new(0,0)), ([Drawing.PointF]::new($s,$s)), ([Drawing.Color]::FromArgb(255,0x2A,0x4C,0xA8)), ([Drawing.Color]::FromArgb(255,0x0A,0x14,0x40))
    $g.FillPath($bg, $path)
    $th = [single]($n * 0.10); $m = [single]($n * 0.17)
    $rc = New-Object Drawing.RectangleF $m, $m, ($s - 2*$m), ($s - 2*$m)
    $track = New-Object Drawing.Pen ([Drawing.Color]::FromArgb(70,255,255,255)), $th
    $g.DrawEllipse($track, $rc)
    $arc = New-Object Drawing.Pen ([Drawing.Color]::FromArgb(255,0x30,0xD1,0x58)), $th
    $arc.StartCap = 'Round'; $arc.EndCap = 'Round'
    $g.DrawArc($arc, $rc, -90, 250)
    $arc2 = New-Object Drawing.Pen ([Drawing.Color]::FromArgb(255,0xFF,0xD6,0x0A)), $th
    $arc2.StartCap = 'Round'; $arc2.EndCap = 'Round'
    $g.DrawArc($arc2, $rc, 165, 30)
    # nhiệt kế
    $w = New-Object Drawing.Pen ([Drawing.Color]::White), ([single]($n * 0.045))
    $w.StartCap = 'Round'; $w.EndCap = 'Round'
    $cx = $s / 2; $bulb = [single]($n * 0.085)
    $g.DrawLine($w, $cx, [single]($n*0.33), $cx, [single]($n*0.55))
    $g.FillEllipse([Drawing.Brushes]::White, $cx - $bulb, [single]($n*0.58) - $bulb, 2*$bulb, 2*$bulb)
    $ms = New-Object IO.MemoryStream
    $b.Save($ms, [Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $b.Dispose()
    return ,$ms.ToArray()
}
$sizes = 256, 48, 32, 16
$pngs = @(); foreach ($sz in $sizes) { $pngs += ,(New-IconPng $sz) }

# .ico
$ico = New-Object IO.MemoryStream; $bw = New-Object IO.BinaryWriter $ico
$bw.Write([uint16]0); $bw.Write([uint16]1); $bw.Write([uint16]$sizes.Count)
$off = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $d = [byte]($sizes[$i] % 256)
    $bw.Write($d); $bw.Write($d); $bw.Write([byte]0); $bw.Write([byte]0)
    $bw.Write([uint16]1); $bw.Write([uint16]32); $bw.Write([uint32]$pngs[$i].Length); $bw.Write([uint32]$off)
    $off += $pngs[$i].Length
}
foreach ($p in $pngs) { $bw.Write($p) }
[IO.File]::WriteAllBytes("$OutDir\app.ico", $ico.ToArray())

# .res (Win32 resource file): RT_ICON (3) id 1..n + RT_GROUP_ICON (14) id 1
$res = New-Object IO.MemoryStream; $rw = New-Object IO.BinaryWriter $res
function Write-Res($type, $id, [byte[]]$data) {
    $rw.Write([uint32]$data.Length); $rw.Write([uint32]32)
    $rw.Write([uint16]0xFFFF); $rw.Write([uint16]$type)
    $rw.Write([uint16]0xFFFF); $rw.Write([uint16]$id)
    $rw.Write([uint32]0); $rw.Write([uint16]0x1030); $rw.Write([uint16]0x0409)
    $rw.Write([uint32]0); $rw.Write([uint32]0)
    $rw.Write($data)
    while ($res.Position % 4 -ne 0) { $rw.Write([byte]0) }
}
# mục rỗng bắt buộc ở đầu
$rw.Write([uint32]0); $rw.Write([uint32]32); $rw.Write([uint16]0xFFFF); $rw.Write([uint16]0); $rw.Write([uint16]0xFFFF); $rw.Write([uint16]0)
$rw.Write([uint32]0); $rw.Write([uint16]0); $rw.Write([uint16]0); $rw.Write([uint32]0); $rw.Write([uint32]0)
for ($i = 0; $i -lt $sizes.Count; $i++) { Write-Res 3 ($i + 1) $pngs[$i] }
$grp = New-Object IO.MemoryStream; $gw = New-Object IO.BinaryWriter $grp
$gw.Write([uint16]0); $gw.Write([uint16]1); $gw.Write([uint16]$sizes.Count)
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $d = [byte]($sizes[$i] % 256)
    $gw.Write($d); $gw.Write($d); $gw.Write([byte]0); $gw.Write([byte]0)
    $gw.Write([uint16]1); $gw.Write([uint16]32); $gw.Write([uint32]$pngs[$i].Length); $gw.Write([uint16]($i + 1))
}
Write-Res 14 1 $grp.ToArray()
[IO.File]::WriteAllBytes("$OutDir\app.res", $res.ToArray())
"ok ico=$((Get-Item "$OutDir\app.ico").Length) res=$((Get-Item "$OutDir\app.res").Length)"
