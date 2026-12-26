# OpenRunner

[English](README.md)

OpenRunner, GitHub Actions (`github.com`) için Rust ile yazılmış açık kaynak bir self-hosted runner'dır.

Tek bir `openrunner` süreci birçok repository, organization ve enterprise kaydına eşzamanlı hizmet verir ve boşta beklerken çok az bellek kullanır.

[![OpenRunner'ın tanıtım filmi: resmi runner ile bellek karşılaştırması, çalışan job'lar, canlı log, hata veren bir job, yeni kayıt, ayarlar ve MCP ile bağlanan bir yapay zekâ istemcisi](docs/assets/openrunner-demo.webp)](https://openrunner.keremgok.tr/assets/openrunner-demo.mp4)

Filmi yüksek kalitede ve sesli açmak için görüntüye tıklayın. Web arayüzünün nasıl açılacağı [Web Arayüzü ve MCP](docs/web-interface.tr.md) kılavuzunda anlatılır.

## Hedefler

- Tek süreç, birçok repository, organization ve enterprise kaydına hizmet verir.
- Runner job beklerken az bellek kullanır.
- Linux (`x64` ve `arm64`), Apple Silicon macOS (`arm64`) ve Windows (`x64` ve `arm64`) desteklenir. Windows düz job'ları makinenin üzerinde çalıştırır; `container:`, `services:` ve Docker action'larını reddeder.
- Linux ve macOS üzerinde `execution_mode` varsayılan olarak `auto` (hibrit) çalışır: düz job'lar Docker gerekmeden doğrudan host üzerinde yürütülür; `container:`, `services:` veya Docker/Dockerfile action kullanan job'lar Docker mevcutsa container ile çalışır ve açılan container'lar job bitince silinir. `execution_mode` ayarı global veya kayıt bazında `host` ya da `container` olarak sabitlenebilir.
- `github.com`.

## Dokümantasyon

Tam dokümantasyon sitesini **https://openrunner.keremgok.tr/tr/** adresinden okuyabilir veya aşağıdaki konu kılavuzlarını doğrudan açabilirsiniz:

| Kılavuz                                                                 | İçerik                                                                                                                                                                                       |
|-------------------------------------------------------------------------|----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| [Genel Bakış](docs/index.tr.md)                                         | Özellikler, desteklenen platformlar ve dokümantasyon haritası                                                                                                                                |
| [Hızlı Başlangıç](docs/getting-started.tr.md)                           | İndirme, imza doğrulama, servis kurulumu, kayıt ekleme ve test workflow                                                                                                                      |
| [Kurulum](docs/installation.tr.md)                                      | Release dosyaları, `.deb` ve `.rpm` paketleri, Homebrew, `deploy/install.sh`, SELinux `bin_t`, `deploy/install-macos.sh`, Windows için `deploy/install.ps1` ve kaynaktan build               |
| [CLI Referansı](docs/cli.tr.md)                                         | `configure`, `remove`, `run`, `update`, `reload`, `list`, `status`, `doctor`, `settings`, `set`, `web-password`, `mcp-token`, `app connect`, uyumluluk flag'leri ve `ACTIONS_RUNNER_INPUT_*` |
| [Yapılandırma](docs/configuration.tr.md)                                | `config.toml`, `OPENRUNNER_*` değişkenleri, kayıt bazlı sınırlar ve ortam değişkenleri, proxy ve HTTP ayarları                                                                               |
| [GitHub App ile Kayıt](docs/github-app.tr.md)                           | Sunucuyu bir kez bağlama ve repolarını GitHub'da seçme; sunucuda token yazılmaz                                                                                                              |
| [Web Arayüzü ve MCP](docs/web-interface.tr.md)                          | Servisi tarayıcıdan veya yapay zekâ istemcisinden yönetme, SSH tüneli, reverse proxy ve MCP tool'ları                                                                                        |
| [Çalışma Modları](docs/execution-modes.tr.md)                           | `auto`, `host` ve `container` davranışları, Docker olmayan makineler ve Node.js `externals`                                                                                                  |
| [Job Image'ları](docs/job-images.tr.md)                                 | Sık kullanılan araçları içeren image'lar, dillere özel image'lar, tag'ler ve sabit sürümler                                                                                                  |
| [Güvenlik ve Hook'lar](docs/security-and-hooks.tr.md)                   | Fork PR engelleme, `0600` izinleri, maskeleme, TLS, `systemd` sertleştirme ve job hook'ları                                                                                                  |
| [Gözlemlenebilirlik ve Bakım](docs/observability-and-maintenance.tr.md) | Prometheus `/metrics`, açılış crash temizliği, ortak cache'ler, eski Docker image'larının silinmesi ve tanılama logları                                                                      |
| [Güncelleme ve Sorun Giderme](docs/updating-and-troubleshooting.tr.md)  | İmzalı `openrunner update`, servis yeniden başlatma ve yaygın hata çözümleri                                                                                                                 |
| [Performans Karşılaştırmaları](docs/benchmarks.tr.md)                   | Yan yana boşta bellek, test repository'si ve gerçek Go servis repository'si karşılaştırması                                                                                                  |
| [Runner Protokolü](docs/protocol.tr.md)                                 | Kaynak referansları ve temizlenmiş kayıtlarla desteklenen HTTP/WebSocket protokolü                                                                                                           |

## Performans Özeti

Boştaki bellek kullanımı AlmaLinux arm64 üzerinde, iki runner da aynı üç repository'ye hizmet verirken ölçüldü. Tablo, resmi runner'ın (`actions/runner`, commit `2c08e0f25a4a47d58d3b7a04f70bb13cd84861e6`) en düşük sonucunu OpenRunner'ın en yüksek sonucuyla karşılaştırır. OpenRunner bu karşılaştırmada 33 kat az bellek kullandı:

| Runner                 | Kayıt | Servis | Süreç | Thread | `Pss` (kB) | `Pss_Anon` (kB) | `Pss_File` (kB) | `Pss_Shmem` (kB) | `VmRSS` (kB) |
|------------------------|-------|--------|-------|--------|------------|-----------------|-----------------|------------------|--------------|
| Resmi `actions/runner` | 3     | 3      | 6     | 65     | 272278     | 104336          | 115754          | 52190            | 299072       |
| OpenRunner             | 3     | 1      | 1     | 1      | 8156       | 1064            | 7092            | 0                | 8168         |

Workflow uyumluluğu `actions/runner` commit `d1eb12d4b115c301201de27d667284e1a80f2ab5` ile karşılaştırıldı. 13 test repository workflow'unun tamamı (`container`, `services`, `docker-build`, composite/container action'lar, `cancel`, `timeout` ve `pull-request` dahil) ile gerçek bir Go servis repository'sinin CI ve temizlik workflow'ları iki runner'da da aynı sonuçları, secret maskelerini (`***`) ve annotation'ları üretti. Tüm tablolar için [Performans Karşılaştırmaları](docs/benchmarks.tr.md) sayfasına bakın.

## Hızlı Başlangıç

Statik Linux binary'leri (`openrunner-linux-x64` ve `openrunner-linux-arm64`), Apple Silicon macOS binary'si (`openrunner-darwin-arm64`), Windows binary'leri (`openrunner-windows-x64.exe` ve `openrunner-windows-arm64.exe`) ile `install.ps1`, Linux için `.deb` ve `.rpm` paketleri, `SHA256SUMS` ve `.minisig` imzaları GitHub Releases sayfasında yayınlanır.

İndirilen dosyaları gömülü public key üzerinden `minisign` ile doğrulayıp kurun ve kayıt ekleyin:

```sh
minisign -Vm SHA256SUMS -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
sha256sum -c SHA256SUMS --ignore-missing
minisign -Vm openrunner-linux-x64 -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
```

### Linux (`systemd`)

`.deb` veya `.rpm` paketi OpenRunner'ı kurar ve servisi başlatır:

```sh
sudo apt install ./openrunner_<sürüm>_amd64.deb      # Debian, Ubuntu
sudo dnf install ./openrunner-<sürüm>-1.x86_64.rpm   # RHEL, AlmaLinux, Fedora
sudo -u openrunner openrunner configure --unattended --url <url> --token <token> --registration <ad>
```

Kurulum script'i ile:

```sh
sudo deploy/install.sh --binary ./openrunner-linux-x64 --version <sürüm> --apply
sudo -u openrunner openrunner configure --unattended --url <url> --token <token> --registration <ad>
sudo systemctl enable --now openrunner
```

### macOS (Apple Silicon, `LaunchAgent`)

Homebrew ile tek komut OpenRunner'ı kurar ve servisi başlatır:

```sh
brew install --cask KilimcininKorOglu/tap/openrunner
openrunner configure --unattended --url <url> --token <token> --registration <ad>
```

Kurulum script'i ile:

```sh
deploy/install-macos.sh --binary ./openrunner-darwin-arm64 --version <sürüm> --apply
OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml" "$HOME/.local/bin/openrunner" configure --unattended --url <url> --token <token> --registration <ad>
```

### Windows (servis)

Komutları yönetici olarak açtığınız PowerShell'de çalıştırın. `openrunner` komutunun bulunması için ikinci komutu yeni bir pencerede verin:

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -Binary .\openrunner-windows-x64.exe -Version <sürüm> -Apply
openrunner configure --unattended --url <url> --token <token> --registration <ad>
```

Tüm seçenekler ve ayrıntılar için [Hızlı Başlangıç](docs/getting-started.tr.md), [Kurulum](docs/installation.tr.md), [Yapılandırma](docs/configuration.tr.md) ve [Güncelleme ve Sorun Giderme](docs/updating-and-troubleshooting.tr.md) kılavuzlarına bakın.

## Kodlama Agent'ları için Plugin

Plugin, bir repository'nin GitHub Actions job'larını OpenRunner sunucunuza taşıyan bir skill getirir. Plugin'i agent'ınıza bir kez kurun. Ardından repository'yi agent'ta açın ve job'ları OpenRunner'a taşımasını isteyin.

| Agent              | Kurulum                                                                                                          | Güncelleme                                                                               |
|--------------------|------------------------------------------------------------------------------------------------------------------|------------------------------------------------------------------------------------------|
| Claude Code        | Oturum içinde: `/plugin install openrunner --marketplace Open-Runner/OpenRunner`                                 | Auto-update'i bir kez açtıktan sonra otomatik: `/plugin`, **Marketplaces**, `openrunner` |
| Codex              | `codex plugin marketplace add Open-Runner/OpenRunner`, ardından `codex plugin add openrunner@openrunner`         | Codex her açıldığında otomatik                                                           |
| OpenCode           | `opencode plugin add 'github:Open-Runner/OpenRunner#main::path:plugins/openrunner'`                              | Açılışta ve 24 saatte bir otomatik                                                       |
| Devin CLI          | `devin plugins install 'Open-Runner/OpenRunner#plugins/openrunner'`                                              | `devin plugins update openrunner`                                                        |
| GitHub Copilot CLI | `copilot plugin marketplace add Open-Runner/OpenRunner`, ardından `copilot plugin install openrunner@openrunner` | `copilot plugin update openrunner` veya ayarlarda `autoUpdate: true` ile otomatik        |
| Antigravity        | `agy plugin install https://github.com/Open-Runner/OpenRunner/tree/main/plugins/openrunner`                      | Kurulum komutunu yeniden çalıştırın                                                      |

Skill'i daha önce `~/.claude/skills/openrunner/` altına kopyaladıysanız o kopyayı silin, çünkü kopya güncelleme almaz.

## Repository Yapısı

- `crates/openrunner-protocol/`: runner protokolünün istemcisi.
- `crates/openrunner/`: `openrunner` binary'si.
- `plugins/openrunner/`: [kodlama agent'ları için plugin](#kodlama-agentları-için-plugin). Bir repository'yi OpenRunner sunucusuna taşıyan skill bunun içindedir.
- `docs/`: iki dilli son kullanıcı kılavuzları (`*.md` / `*.tr.md`) ve `protocol.tr.md` (GitHub Pages için `mkdocs.yml`).
- `tests/fixtures/protocol/`: GitHub ile iki runner istemcisi arasında kaydedilmiş protokol trafiği (secret'lar, hesap adları ve ID'ler sahte değerlerle değiştirilmiştir).
- `tools/capture/`: kaydedilmiş trafiği temizleyen ve sızıntı kontrolü yapan araçlar. Ayrıntılar için [tools/capture/README.md](tools/capture/README.md) dosyasına bakın.

## Build

Rust toolchain'i `rust-toolchain.toml` dosyasında sabitlenmiştir.

- `make check`: biçim kontrolü, clippy, testler (web arayüzünün script'leri için Node.js gerekir), cyclomatic complexity sınırı (`lizard -C 10`) ve capture araçlarının kontrolleri (`uv`, `pyright`).
- `make musl`: `cargo-zigbuild` ve `tools/icu/build.sh` içindeki sabitlenen Zig sürümü (`zig_pin`, `ZIG_PYTHON`) ile x64 ve arm64 Linux için statik release binary'leri.
- Apple Silicon macOS release binary'si: macOS üzerinde `tools/icu/build.sh aarch64-apple-darwin` ve ardından `cargo build --release --target aarch64-apple-darwin` çalıştırın.

## Lisans

OpenRunner şu iki lisanstan biriyle lisanslanmıştır, seçim sizindir:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

Aksini açıkça belirtmediğiniz sürece, bu projeye eklenmek üzere gönderdiğiniz her katkı, Apache-2.0 lisansındaki tanıma göre, ek bir koşul olmadan yukarıdaki iki lisansla lisanslanır.
