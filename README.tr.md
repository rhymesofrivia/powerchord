<div align="center">
  <img src="apps/powerchord-gui/src-tauri/icons/128x128.png" width="72" alt="">
  <h1>PowerChord</h1>
  <p>Linux dizüstü bilgisayarlar için güç profilleri, fan eğrileri ve hibrit grafik yönetimi.</p>
  <p><a href="README.md">English</a> · <a href="#kurulum">Kurulum</a> · <a href="docs/GUIDE.md">Komut satırı</a> · <a href="docs/ROADMAP.md">Yol haritası</a></p>
</div>

![Profil geçişleri, fanlar, pil, klavye ve sistem özeti](docs/media/powerchord.gif)

<p align="center"><em>Tutulma teması · Simülasyon verileri</em></p>

PowerChord, pilde ve prize bağlıyken kullandığın güç profillerini hatırlar. Tek bir profille işlemci önceliğini, fanları, ekran kartının güç sınırını, ekran yenileme hızını ve istersen parlaklığı değiştirebilirsin.

**Donanım desteği** · Referans cihaz Ryzen 7 7840HS ve RTX 4060 Laptop GPU bulunan Acer Nitro 16 AN16-41. PowerChord cihazın sunduğu ayarları algılar, kalanını cihaz yazılımına bırakır. Kullanılabilen ayarlar çekirdeğe, sürücülere ve cihaz yazılımına bağlı. [Hangi cihazda neyin denendiğine](docs/COMPATIBILITY.md) bakabilirsin. Simülasyon için Acer cihaz gerekmiyor.

## Kurulum

Linux masaüstünde Git, kararlı Rust ve Cargo, güncel Node.js LTS ve npm ile [Tauri 2 Linux bağımlılıklarını](https://v2.tauri.app/start/prerequisites/#linux) kur. Normal kullanıcı hesabınla çalıştır.

```sh
git clone https://github.com/rhymesofrivia/powerchord.git
cd powerchord
npm --prefix apps/powerchord-gui ci
npm --prefix apps/powerchord-gui run build
cargo build --locked --workspace
```

Özel bir simülasyon servisi başlatmak ve simülasyonu açıkça etkinleştirmek için [geliştirici kılavuzunu](docs/GUIDE.md#try-a-local-model-workload) izle. Normal masaüstü uygulaması gerçek PowerChord servisine bağlanır ve bağlantı kesilirse otomatik olarak yeniden dener.

## Sistem kurulumu

systemd, D-Bus, util-linux (`runuser`) ve yukarıdaki derleme araçlarının kurulu olduğu bir dağıtımda depo kökünden çalıştır:

```sh
sudo ./scripts/install.sh
powerchord status
powerchord mode medium
powerchord battery-limit on  # tam şarjı geri açmak için off
powerchord display status
```

Kurulum derlemeyi normal kullanıcı hesabıyla yapar (`target/release` içindeki hazır ikilileri kullanmak için `--prebuilt` ekle). Varsa DAMX, power-profiles-daemon, tuned-ppd ve TLP servislerini durdurup maskeler ve PowerChord'u KDE/GNOME güç menüleri için etkinleştirir. Hatalı kurulum önceki durumu geri yükler. Kaldırmak ve önceki güç servislerini geri vermek için `sudo ./scripts/uninstall.sh` çalıştır (yapılandırmayı da silmek için `--purge`).

**Arch/CachyOS** · `packaging/arch` içinden `makepkg -s` ile yerel Git HEAD sürümünü derle ve ana `powerchord` paketini kur. Varsa çakışan servisleri `sudo systemctl mask --now power-profiles-daemon.service damx-daemon.service` ile maskeleyip `sudo systemctl enable --now powerchordd.service` çalıştır. İsteğe bağlı Acer DKMS paketi yalnızca uyumlu Acer cihazlar içindir; ilgili kernel headers paketlerini gerektirir ve `acer_wmi` ile `linuwu_sense` modüllerini kara listeye alır.

## Ekranlar

| [Özet](docs/media/overview.png) | [Performans & Fan](docs/media/cooling.png) |
| --- | --- |
| ![İşlemci ve ekran kartı sıcaklık geçmişi](docs/media/overview.png) | ![Fan kadranları ve GPU güç sınırı](docs/media/cooling.png) |
| Son bir dakikanın sıcaklıklarını ve fan devirlerini karşılaştır. | Otomatik kontrol, tam hız, manuel alt sınır veya sıcaklığa bağlı eğri seç. |
| **[Pil & GPU](docs/media/battery.png)** | **[Klavye & Cihaz](docs/media/keyboard.png)** |
| ![Pil koruması ve GPU durumu](docs/media/battery.png) | ![Dört bölgeli klavye aydınlatması](docs/media/keyboard.png) |
| Harici GPU’yu uyanık tutan işlemleri incele. Desteklenen cihazlarda şarjı %80 ile sınırla. | Dört aydınlatma bölgesini, ışık zaman aşımını ve temayı değiştir. |

## Varsayılan profiller

| Profil | CLI | GPU hedefi | Ekran |
| --- | --- | --- | ---: |
| Düşük | `low` | Uyku (D3cold) | 60 Hz |
| Orta | `medium` | Serin denge (~%62 azami saat, ~75 °C) | 165 Hz |
| Yüksek | `high` | Verimli tavan (~%80 azami saat, ≤86 °C) | 165 Hz |
| Unleashed | `unleashed` | Serbest (firmware tavanı) | 165 Hz |

Doğrudan Watt sınırı destekleyen GPU’larda `powerchord tgp <W>` ile açık bir sınır verebilirsin (`default` ile temizlenir). Watt yazımı kilitli mobil VBIOS GPU’larda PowerChord canlı Watt ve aktif firmware tavanını gösterir, yukarıdaki oransal saat/sıcaklık dengelemesini otomatik uygular — uyuyan GPU’yu asla uyandırmaz ve kapanışta sıfırlar. **Pil & GPU** sekmesinden **Oyun** ve **Yerel LLM** algılandığında hangi profile geçileceğini seçebilirsin. Acer Nitro v4 dizüstü bilgisayarlarda fiziksel mod tuşu **Orta → Yüksek → Unleashed** arasında LED renkleriyle (`sarı → kırmızı → mor`) senkronize geçiş yapar. İstenen yenileme hızını desteklemeyen ekran mevcut modunda kalır. **Manuel** fan ayarı minimum hızı belirler. Sıcaklık artınca eğri fanı hızlandırabilir.

Ayarları değiştirmek için etkin bir yerel oturum gerekir. SSH üzerinden `sudo` kullan.

## Teknik belgeler

- [Sürüm notları ve eski sürüme dönüş](docs/RELEASE_NOTES.md) · [Sürüm kabul kontrol listesi](docs/RELEASE_CHECKLIST.md)
- [Simülasyon, salt okunur donanım kontrolü ve sorun giderme](docs/GUIDE.md)
- [Mimari](docs/ARCHITECTURE.md) · [Katkı rehberi](CONTRIBUTING.md) · [Güvenlik bildirimi](SECURITY.md)

[Rust çalışma alanı](Cargo.toml) [MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE) lisanslıdır. [Acer WMI sürücüsü](drivers/powerchord-acer-wmi/powerchord_acer_wmi.c) kendi [GPL-2.0-or-later lisansı](drivers/powerchord-acer-wmi/LICENSE) ve kaynak atıflarıyla geliyor.
