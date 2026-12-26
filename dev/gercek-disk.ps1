# Windows'un kendi biçimlendirdiği sanal disklerde siler, kurtarır ve bayt bayt karşılaştırır.
# Yönetici ister. GitHub'ın geçici makinelerinde çalışmak için yazıldı.
param([Parameter(Mandatory)][string]$Cli)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$Cli = (Resolve-Path $Cli).Path
$root = Join-Path ([IO.Path]::GetTempPath()) "ege-deneme-$PID"
New-Item -ItemType Directory $root | Out-Null
$failed = 0

# Örnekler: gerçek resimler, Windows'un kendi sesleri, küçük ve parçalı dosyalar
Add-Type -AssemblyName System.Drawing
$samples = "$root\ornekler"
New-Item -ItemType Directory "$samples\Tatil Klasörü\Alt" -Force | Out-Null
$random = [Random]::new(7)
foreach ($i in 0..5) {
  $bitmap = [Drawing.Bitmap]::new(900, 600)
  $graphics = [Drawing.Graphics]::FromImage($bitmap)
  foreach ($n in 0..400) {
    $brush = [Drawing.SolidBrush]::new([Drawing.Color]::FromArgb($random.Next(256), $random.Next(256), $random.Next(256)))
    $graphics.FillEllipse($brush, $random.Next(900), $random.Next(600), $random.Next(10, 200), $random.Next(10, 200))
  }
  $graphics.Dispose()
  $bitmap.Save("$samples\Tatil Klasörü\Fotoğraf $i.jpg", [Drawing.Imaging.ImageFormat]::Jpeg)
  if ($i -eq 0) { $bitmap.Save("$samples\Tatil Klasörü\Alt\Şelale.png", [Drawing.Imaging.ImageFormat]::Png) }
  $bitmap.Dispose()
}
Get-ChildItem "$env:SystemRoot\Media\*.wav" | Select-Object -First 3 | Copy-Item -Destination $samples
[IO.File]::WriteAllText("$samples\küçük not.txt", 'Bu not çok küçük.')
$bytes = [byte[]]::new(6MB); $random.NextBytes($bytes)
[IO.File]::WriteAllBytes("$samples\parcali.bin", $bytes)

function Get-Hashes($folder) { Get-ChildItem $folder -Recurse -File | Where-Object Name -ne 'kurtarma-raporu.csv' | ForEach-Object { (Get-FileHash $_.FullName).Hash } }

foreach ($format in 'NTFS', 'FAT32', 'exFAT') {
  $vhd = "$root\$format.vhd"
  Set-Content "$root\dp.txt" "create vdisk file=`"$vhd`" maximum=600 type=fixed" -Encoding Ascii
  diskpart /s "$root\dp.txt" | Out-Null
  try {
    $disk = Mount-DiskImage -ImagePath $vhd -NoDriveLetter -PassThru | Get-DiskImage | Get-Disk
    # Yalnızca az önce oluşturulan sanal diske yazılır.
    if (-not $disk -or $disk.IsBoot -or $disk.IsSystem -or $disk.Number -eq 0 -or $disk.Size -ne 600MB) { throw 'Beklenen sanal disk değil' }
    $number = $disk.Number
    Initialize-Disk -Number $number -PartitionStyle GPT
    $volume = New-Partition -DiskNumber $number -UseMaximumSize -AssignDriveLetter | Format-Volume -FileSystem $format -NewFileSystemLabel EGETEST -Confirm:$false
    $drive = "$($volume.DriveLetter):"
    Set-Content "$drive\kalan.txt" ('silinmedi ' * 2000)
    Get-ChildItem $samples | Where-Object Name -ne 'parcali.bin' | Copy-Item -Destination "$drive\" -Recurse
    if ($format -eq 'NTFS') {
      # Dönüşümlü yazarak dosyayı parçala. FAT türleri silinince parça bilgisini kaybeder.
      $a = [IO.File]::Create("$drive\parcali.bin"); $b = [IO.File]::Create("$drive\ara.bin")
      for ($i = 0; $i -lt $bytes.Length; $i += 65536) { $a.Write($bytes, $i, 65536); $a.Flush($true); $b.Write($bytes, 0, 65536); $b.Flush($true) }
      $a.Close(); $b.Close()
    } else { Copy-Item "$samples\parcali.bin" "$drive\" }
    Write-VolumeCache -DriveLetter $volume.DriveLetter
    Get-ChildItem $samples | ForEach-Object { Remove-Item -LiteralPath "$drive\$($_.Name)" -Recurse -Force }
    Write-VolumeCache -DriveLetter $volume.DriveLetter
    if (Test-Path "$drive\parcali.bin") { throw 'Örnekler silinmedi' }

    "`n=== $format"
    & $Cli kurtar "\\.\PhysicalDrive$number" "$root\$format-disk"
    & $Cli kurtar "\\.\$drive" "$root\$format-harf" | Select-Object -Last 1
    & $Cli kopyala "\\.\PhysicalDrive$number" "$root\$format.img"
    & $Cli kurtar "\\.\PhysicalDrive$number" "$drive\olmaz" 2>&1 | Out-Host
    if ($LASTEXITCODE -eq 0 -or (Test-Path "$drive\olmaz")) { "HATA: aynı diske kaydetme engellenmedi"; $failed++ }
  } finally { Dismount-DiskImage -ImagePath $vhd | Out-Null }
  & $Cli kurtar "$root\$format.img" "$root\$format-kopya" | Select-Object -Last 1

  $wanted = Get-ChildItem $samples -Recurse -File
  foreach ($way in 'disk', 'harf', 'kopya') {
    $got = Get-Hashes "$root\$format-$way"
    $missing = $wanted | Where-Object { (Get-FileHash $_.FullName).Hash -notin $got }
    "$format, ${way}: $($wanted.Count - @($missing).Count)/$($wanted.Count) dosya bayt bayt aynı"
    if ($missing) { "  eksik: $($missing.Name -join ', ')"; $failed++ }
  }
  Remove-Item $vhd, "$root\$format.img"
}
Remove-Item $root -Recurse -Force
if ($failed) { throw "$failed deneme başarısız" }
"`nTüm denemeler geçti."
