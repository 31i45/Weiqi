param(
    [string]$OutDir = "d:\VSCode\Weiqi\crates\weiqi-gui\assets",
    [string]$TempDir = $env:TEMP
)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

function New-BoardBitmap([int]$size) {
    $s = $size / 256.0
    $bmp = [System.Drawing.Bitmap]::new($size, $size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality

    # rounded square board
    $radius = 46.0 * $s
    $d = $radius * 2
    $path = [System.Drawing.Drawing2D.GraphicsPath]::new()
    $path.AddArc(0, 0, $d, $d, 180, 90)
    $path.AddArc($size - $d, 0, $d, $d, 270, 90)
    $path.AddArc($size - $d, $size - $d, $d, $d, 0, 90)
    $path.AddArc(0, $size - $d, $d, $d, 90, 90)
    $path.CloseFigure()

    $rect = [System.Drawing.RectangleF]::new(0, 0, $size, $size)
    $woodA = [System.Drawing.Color]::FromArgb(255, 0xE4, 0xB4, 0x5C)
    $woodB = [System.Drawing.Color]::FromArgb(255, 0xC6, 0x8F, 0x2F)
    $wood = [System.Drawing.Drawing2D.LinearGradientBrush]::new($rect, $woodA, $woodB, [single]45.0)
    $g.FillPath($wood, $path)

    # subtle inner highlight
    $inset = 3.0 * $s
    $inner = [System.Drawing.RectangleF]::new($inset, $inset, $size - $inset * 2, $size - $inset * 2)
    $ir = 40.0 * $s
    $id = $ir * 2
    $innerPath = [System.Drawing.Drawing2D.GraphicsPath]::new()
    $innerPath.AddArc($inner.X, $inner.Y, $id, $id, 180, 90)
    $innerPath.AddArc($inner.Right - $id, $inner.Y, $id, $id, 270, 90)
    $innerPath.AddArc($inner.Right - $id, $inner.Bottom - $id, $id, $id, 0, 90)
    $innerPath.AddArc($inner.X, $inner.Bottom - $id, $id, $id, 90, 90)
    $innerPath.CloseFigure()
    $hiPen = [System.Drawing.Pen]::new([System.Drawing.Color]::FromArgb(70, 0xFF, 0xF4, 0xDC), [single][Math]::Max(1.0 * $s, 0.6))
    $g.DrawPath($hiPen, $innerPath)

    # outer edge
    $edgePen = [System.Drawing.Pen]::new([System.Drawing.Color]::FromArgb(255, 0x7E, 0x55, 0x18), [single][Math]::Max(3.0 * $s, 0.8))
    $g.DrawPath($edgePen, $path)

    # grid: keep 19 lines for larger sizes, simplify so 16px still reads as a board
    $lines = if ($size -ge 48) { 19 } elseif ($size -ge 32) { 13 } elseif ($size -ge 24) { 7 } else { 5 }
    $margin = if ($size -ge 24) { 32.0 * $s } else { 2.5 }
    $span = $size - $margin * 2
    $step = $span / ($lines - 1)
    $gridAlpha = if ($size -ge 128) { 120 } elseif ($size -ge 48) { 150 } elseif ($size -ge 32) { 175 } elseif ($size -ge 24) { 205 } else { 225 }
    $gridWidth = if ($size -ge 48) { [Math]::Max(1.0 * $s, 0.6) } elseif ($size -ge 32) { 0.75 } elseif ($size -ge 24) { 0.85 } else { 1.0 }
    $gridPen = [System.Drawing.Pen]::new([System.Drawing.Color]::FromArgb($gridAlpha, 0x4A, 0x33, 0x0D), [single]$gridWidth)
    for ($i = 0; $i -lt $lines; $i++) {
        $p = $margin + $i * $step
        $g.DrawLine($gridPen, [single]$margin, [single]$p, [single]($size - $margin), [single]$p)
        $g.DrawLine($gridPen, [single]$p, [single]$margin, [single]$p, [single]($size - $margin))
    }

    # stones at board-relative positions (works for any grid density)
    $stones = @(
        @{ fx = 0.22; fy = 0.22; black = $true },
        @{ fx = 0.50; fy = 0.50; black = $true },
        @{ fx = 0.78; fy = 0.78; black = $true },
        @{ fx = 0.78; fy = 0.22; black = $false },
        @{ fx = 0.22; fy = 0.78; black = $false }
    )
    $r = [Math]::Max(10.0 * $s, 1.6)
    if ($size -lt 24) { $r = 1.35 }
    foreach ($stone in $stones) {
        $cx = $margin + $stone.fx * $span
        $cy = $margin + $stone.fy * $span
        $box = [System.Drawing.RectangleF]::new([single]($cx - $r), [single]($cy - $r), [single]($r * 2), [single]($r * 2))
        if ($size -ge 24) {
            $shadow = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(70, 0x00, 0x00, 0x00))
            $g.FillEllipse($shadow, [single]($box.X + 0.8 * $s), [single]($box.Y + 1.0 * $s), [single]($box.Width), [single]($box.Height))
            $shadow.Dispose()
        }
        if ($stone.black) {
            $c1 = [System.Drawing.Color]::FromArgb(255, 0x58, 0x58, 0x58)
            $c2 = [System.Drawing.Color]::FromArgb(255, 0x08, 0x08, 0x08)
            $penColor = [System.Drawing.Color]::FromArgb(255, 0x00, 0x00, 0x00)
        } else {
            $c1 = [System.Drawing.Color]::FromArgb(255, 0xFF, 0xFF, 0xFC)
            $c2 = [System.Drawing.Color]::FromArgb(255, 0xD2, 0xCC, 0xBC)
            $penColor = [System.Drawing.Color]::FromArgb(255, 0x6B, 0x62, 0x50)
        }
        $brush = [System.Drawing.Drawing2D.LinearGradientBrush]::new($box, $c1, $c2, [single]135.0)
        $g.FillEllipse($brush, $box)
        $brush.Dispose()
        $pen = [System.Drawing.Pen]::new($penColor, [single][Math]::Max(0.8 * $s, 0.45))
        $g.DrawEllipse($pen, $box)
        $pen.Dispose()
    }

    $gridPen.Dispose()
    $edgePen.Dispose()
    $hiPen.Dispose()
    $wood.Dispose()
    $path.Dispose()
    $innerPath.Dispose()
    $g.Dispose()
    return $bmp
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# 256px master: png + raw rgba for runtime window icon
$master = New-BoardBitmap 256
$master.Save((Join-Path $OutDir "weiqi-256.png"), [System.Drawing.Imaging.ImageFormat]::Png)

$rect256 = [System.Drawing.Rectangle]::new(0, 0, 256, 256)
$locked = $master.LockBits($rect256, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$stride = $locked.Stride
$raw = [byte[]]::new($stride * 256)
[System.Runtime.InteropServices.Marshal]::Copy($locked.Scan0, $raw, 0, $raw.Length)
$master.UnlockBits($locked)

$rgba = [byte[]]::new(256 * 256 * 4)
for ($y = 0; $y -lt 256; $y++) {
    for ($x = 0; $x -lt 256; $x++) {
        $i = $y * $stride + $x * 4
        $o = ($y * 256 + $x) * 4
        $rgba[$o] = $raw[$i + 2]
        $rgba[$o + 1] = $raw[$i + 1]
        $rgba[$o + 2] = $raw[$i]
        $rgba[$o + 3] = $raw[$i + 3]
    }
}
[System.IO.File]::WriteAllBytes((Join-Path $OutDir "weiqi-256.rgba"), $rgba)
$master.Dispose()

# per-size PNG frames for the ico (PNG-compressed entries, Vista+)
$sizes = 16, 24, 32, 48, 64, 128, 256
$pngBytes = @{}
foreach ($s in $sizes) {
    $bmp = if ($s -eq 256) { (New-BoardBitmap 256) } else { New-BoardBitmap $s }
    $tmp = Join-Path $TempDir "weiqi-icon-$s.png"
    $bmp.Save($tmp, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
    $pngBytes[$s] = [System.IO.File]::ReadAllBytes($tmp)
    Remove-Item -LiteralPath $tmp -Force
}

$icoPath = Join-Path $OutDir "weiqi.ico"
$ms = [System.IO.MemoryStream]::new()
$bw = [System.IO.BinaryWriter]::new($ms)
$bw.Write([uint16]0)
$bw.Write([uint16]1)
$bw.Write([uint16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
foreach ($s in $sizes) {
    $dim = if ($s -ge 256) { 0 } else { $s }
    $bw.Write([byte]$dim)
    $bw.Write([byte]$dim)
    $bw.Write([byte]0)
    $bw.Write([byte]0)
    $bw.Write([uint16]1)
    $bw.Write([uint16]32)
    $bw.Write([uint32]$pngBytes[$s].Length)
    $bw.Write([uint32]$offset)
    $offset += $pngBytes[$s].Length
}
foreach ($s in $sizes) {
    $bw.Write([byte[]]$pngBytes[$s])
}
$bw.Flush()
[System.IO.File]::WriteAllBytes($icoPath, $ms.ToArray())
$bw.Dispose()
$ms.Dispose()

Get-ChildItem -Path $OutDir -Filter "weiqi*" | ForEach-Object {
    "{0} {1} bytes" -f $_.Name, $_.Length
}
