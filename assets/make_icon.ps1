Add-Type -AssemblyName System.Drawing
$s=256
$bmp=New-Object System.Drawing.Bitmap $s,$s
$g=[System.Drawing.Graphics]::FromImage($bmp)
$g.SmoothingMode='AntiAlias'; $g.Clear([System.Drawing.Color]::Transparent)
# 圓角底板（深藍→青）
$path=New-Object System.Drawing.Drawing2D.GraphicsPath
$r=48; $d=$r*2
$path.AddArc(0,0,$d,$d,180,90); $path.AddArc($s-$d,0,$d,$d,270,90); $path.AddArc($s-$d,$s-$d,$d,$d,0,90); $path.AddArc(0,$s-$d,$d,$d,90,90); $path.CloseFigure()
$br=New-Object System.Drawing.Drawing2D.LinearGradientBrush ([System.Drawing.Point]::new(0,0)),([System.Drawing.Point]::new($s,$s)),([System.Drawing.Color]::FromArgb(255,12,32,64)),([System.Drawing.Color]::FromArgb(255,10,120,140))
$g.FillPath($br,$path)
# 金色邊框
$pen=New-Object System.Drawing.Pen ([System.Drawing.Color]::FromArgb(255,200,160,70)),8
$g.DrawPath($pen,$path)
# 信封
$white=[System.Drawing.Brushes]::WhiteSmoke
$g.FillRectangle($white,48,84,160,108)
$lp=New-Object System.Drawing.Pen ([System.Drawing.Color]::FromArgb(255,12,32,64)),8
$g.DrawLines($lp,@([System.Drawing.Point]::new(48,84),[System.Drawing.Point]::new(128,148),[System.Drawing.Point]::new(208,84)))
# 通知圓點（金）
$gold=New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(255,230,185,80))
$g.FillEllipse($gold,158,50,64,64)
$g.DrawEllipse((New-Object System.Drawing.Pen ([System.Drawing.Color]::FromArgb(255,12,32,64)),6),158,50,64,64)
$g.Dispose()
$dir=Split-Path $MyInvocation.MyCommand.Path
$png=Join-Path $dir 'icon.png'
$bmp.Save($png,[System.Drawing.Imaging.ImageFormat]::Png); $bmp.Dispose()
# PNG 包成 ICO
$pb=[System.IO.File]::ReadAllBytes($png)
$ms=New-Object System.IO.MemoryStream; $w=New-Object System.IO.BinaryWriter $ms
$w.Write([uint16]0);$w.Write([uint16]1);$w.Write([uint16]1)
$w.Write([byte]0);$w.Write([byte]0);$w.Write([byte]0);$w.Write([byte]0);$w.Write([uint16]1);$w.Write([uint16]32);$w.Write([uint32]$pb.Length);$w.Write([uint32]22)
$w.Write($pb); $w.Flush()
[System.IO.File]::WriteAllBytes((Join-Path $dir 'icon.ico'),$ms.ToArray())
"ok"
