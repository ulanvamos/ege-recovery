# Veri kurtarma programı: tasarım

Üçüncü sürüm, 27 Aralık 2026: Rust ve GitHub Actions.

## Kullanıcının kararları

- Açık kaynak ve ücretsiz. Satış gündemde değil.
- Rust ile yazılacak, GitHub Actions'ta derlenecek.
- Birinci öncelik resim, video ve ses: eski yeni bütün türler, bozuk olanı da kurtarmayı dene.
- Hard disk, SSD ve diğer bütün depolama aygıtları kapsamda.
- İlk gerçek ihtiyaç: bir arkadaşının hard diskindeki silinmiş dosyalar.

## Değişmez kurallar

- Kaynak diske asla yazılmaz. `Backend` arayüzünde yazma işlemi yoktur.
- Taranan diske kaydetme engellenir. Hedefin diski anlaşılamazsa da engellenir.
- "Sağlam" yalnızca içerik çözüldüyse veya sağlama toplamı doğrulandıysa denir.
- Onarılan dosya ayrı kaydedilir, ham kurtarılan değiştirilmez.

## Yapı

| Dosya | Görevi |
|---|---|
| `source.rs`, `windows.rs` | Diski veya kopyayı yalnızca okumak için açar |
| `disks.rs` | Diskleri listeler, hedefin güvenli olduğunu denetler |
| `imaging.rs` | Kaldığı yerden sürebilen disk kopyası |
| `fs/` | Bölümleri bulur; NTFS, FAT ve exFAT'te silinmiş kayıtları okur |
| `media.rs` | Resim, video ve ses türlerini uzantı ve içerikten tanır |
| `jpeg.rs`, `validate.rs` | Kurtarılan dosyanın gerçekten sağlam olduğunu denetler |
| `salvage.rs` | Yarım resim, kesik WAV, içteki küçük kopya, önizleme |
| `recover.rs` | Kaydeder ve rapor yazar |
| `photorec.rs` | Derin tarama için PhotoRec'i ayrı program olarak çalıştırır |
| `main.rs`, `bin/ege-cli.rs` | Arayüz ve komut satırı |

C derleyicisi isteyen kütüphane kullanılmaz.

## Medya işlerinin durumu

| İş | Durum |
|---|---|
| Türleri tanıma, resmi ve sesi çözerek denetleme | Var |
| Yarım resmi verme, küçük kopyayı çıkarma | Var |
| Kaydetmeden önce gösterme ve oynatma | Var |
| Video görüntüsünü baştan sona çözme | Sırada, FFmpeg ayrı program olarak |
| Dağılmış video ve fotoğraf parçalarını birleştirme | Sırada, `jpeg.rs` bunun temeli |
| Açılmayan videoyu sağlam bir örnekle onarma | Sırada |
| Windows'un küçük resim önbelleğini tarama | Sırada |

## Sonra

- ext2/3/4, HFS+, APFS'te ad ve klasörle kurtarma (şimdilik yalnızca derin tarama).
- SSD için gölge kopyalar.
- Kayıp bölüm arama.
