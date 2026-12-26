# Ege Recovery

Silinmiş fotoğraf, video, ses ve belgeleri kurtaran açık kaynak Windows programı. Rust ile yazıldı.

## Önce bunu oku

- Dosya kaybettiğin diski kullanmayı bırak. Programı o diske indirme.
- Kurtarılan dosyaları her zaman başka bir diske kaydet. Program aynı diske kaydetmeyi engeller.
- Disk tıkırtı yapıyorsa veya sık kopuyorsa hiçbir program çalıştırma, veri kurtarma servisine götür.
- Yerine yeni dosya yazılmış veriyi hiçbir program geri getiremez.
- SSD'de kalıcı silinen dosyaların içeriği çoğunlukla kısa sürede temizlenir.

## Kullanım

1. `ege-recovery.exe` dosyasını aç, "Yönetici olarak yeniden başlat" düğmesine bas.
2. Mümkünse önce "Diskin kopyasını al", sonra o kopyayı tara.
3. "Hızlı tara" silinen dosyaları adı ve klasörüyle bulur (NTFS, FAT, exFAT).
4. Disk biçimlendirilmişse veya hızlı tarama yetmezse "Derin tara" kullan. Bunun için
   [TestDisk/PhotoRec](https://www.cgsecurity.org/wiki/TestDisk_Download) paketini programın yanındaki `tools` klasörüne aç.

## Neler yapar?

- Resimleri gerçekten açarak, sesleri çözerek denetler. Kanıtlayamadığına "Sağlam" demez.
- Yarım kalan resmin kurtulan bölümünü ayrı bir kopya olarak verir, ham dosyayı değiştirmez.
- Aslı bozulmuş fotoğrafın içindeki küçük kopyayı çıkarır.
- Kaydetmeden önce resmi gösterir, video ve sesi oynatır.
- Bozuk sektörleri atlayarak disk kopyası alır, yarıda kalırsa sürdürür.

Videoların görüntüsü henüz baştan sona çözülerek denetlenmiyor, bu yüzden videolar "Denetlenemedi" olarak görünür.

## Derleme

Derleme ve denemeler GitHub Actions'ta yapılır. Hazır program, son çalışmanın `ege-recovery-windows` paketindedir.
Bilgisayarda denemek için Rust yeterlidir: `dev\derle.ps1 test`

## Lisans

Apache-2.0. PhotoRec (GPL-2.0 veya üstü) ayrı bir programdır ve bu depoda yer almaz.
Kullanılan kütüphanelerin listesi, paketin içindeki `UCUNCU-TARAF.txt` dosyasındadır.
