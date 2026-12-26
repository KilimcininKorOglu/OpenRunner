# OpenRunner

[English](README.md) | [Dokümantasyon](https://openrunner.keremgok.tr/tr/) | [Sürümler](https://github.com/Open-Runner/OpenRunner/releases) | [Değişiklikler](CHANGELOG.md)

OpenRunner, GitHub Actions için Rust ile yazılmış açık kaynak bir self-hosted runner'dır. Tek bir süreç, `github.com` üzerindeki birçok repository, organization ve enterprise'a hizmet verir. Üç kayıtla job beklerken [en fazla yaklaşık 8 MB bellek kullandı](#resmi-runner-ile-karşılaştırma).

[![OpenRunner'ın tanıtım filmi: resmi runner ile bellek karşılaştırması, çalışan job'lar, canlı log, hata veren bir job, yeni kayıt, ayarlar ve MCP ile bağlanan bir yapay zekâ istemcisi](docs/assets/openrunner-demo.webp)](https://openrunner.keremgok.tr/assets/openrunner-demo.mp4)

Filmi yüksek kalitede ve sesli izlemek için görüntüye tıklayın.

## Özellikler

- **Bütün kayıtlar için tek servis**: Yeni bir repository, organization veya enterprise eklemek için ikinci bir kurulum ya da yeniden başlatma gerekmez.
- **Host ve container job'ları**: Düz job'lar doğrudan makinede çalışır ve Docker istemez. `container:`, `services:` veya Docker action kullanan job'lar Docker'da çalışır. İsterseniz sunucu veya kayıt için [tek bir mod seçebilirsiniz](docs/execution-modes.tr.md).
- **GitHub App ile kayıt**: [Sunucuyu bir kez bağlarsınız](docs/github-app.tr.md), ardından repository'leri GitHub'da seçersiniz.
- **Web arayüzü ve MCP sunucusu**: Tarayıcıdan veya bir yapay zekâ istemcisinden [job'ları izler, log'ları okur ve ayarları değiştirirsiniz](docs/web-interface.tr.md). İkisi de varsayılan olarak kapalıdır.
- **İmzalı güncellemeler**: `openrunner update` her sürümün imzasını denetler. Servis, çalışan job'lar bittikten sonra yeniden başlar.

## Desteklenen Platformlar

| Sistem  | Mimari                | Servis          | Docker job'ları |
|---------|-----------------------|-----------------|-----------------|
| Linux   | `x64`, `arm64`        | `systemd`       | Var             |
| macOS   | `arm64` Apple Silicon | `LaunchAgent`   | Var             |
| Windows | `x64`, `arm64`        | Windows servisi | Yok             |

## Hızlı Başlangıç

### 1. Kurulum

Sisteminize uygun dosyaları [Sürümler](https://github.com/Open-Runner/OpenRunner/releases) sayfasından indirin ve [Kurulum](docs/installation.tr.md) kılavuzundaki gibi imzalarını doğrulayın. Homebrew, sürümü kendisi indirir. Aşağıdaki komutların her biri servisi de başlatır.

**Debian ve Ubuntu**

```sh
sudo apt install ./openrunner_<sürüm>_amd64.deb
```

**RHEL, AlmaLinux ve Fedora**

```sh
sudo dnf install ./openrunner-<sürüm>-1.x86_64.rpm
```

**macOS**

```sh
brew install --cask KilimcininKorOglu/tap/openrunner
```

**Windows**, yönetici olarak açılmış PowerShell'de

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -Binary .\openrunner-windows-x64.exe -Version <sürüm> -Apply
```

`arm64`, diğer Linux dağıtımları ve kurulum script'leri [Kurulum](docs/installation.tr.md) kılavuzunda anlatılır.

### 2. Kayıt

GitHub'da **Settings > Actions > Runners > New self-hosted runner** sayfasından bir kayıt token'ı kopyalayın. Ardından şu komutu çalıştırın:

```sh
openrunner configure --unattended --url https://github.com/<hesap>/<repo> --token <token> --registration <ad>
```

- Linux'ta komutun başına `sudo -u openrunner` yazın.
- Windows'ta önce yönetici olarak yeni bir PowerShell penceresi açın.

Çalışan servis kaydı birkaç saniye içinde alır. Her yeni repository için komutu başka bir adla yineleyin.

### 3. Workflow'da Kullanım

```yaml
jobs:
  build:
    runs-on: [self-hosted, openrunner]
```

## Kodlama Agent'ları için Plugin

Plugin, bir repository'nin GitHub Actions job'larını OpenRunner sunucunuza taşıyan bir skill ekler. Plugin'i kurun, repository'yi agent'ınızda açın ve job'ları OpenRunner'a taşımasını isteyin.

| Agent              | Kurulum                                                                                                          | Güncelleme                                                                               |
|--------------------|------------------------------------------------------------------------------------------------------------------|------------------------------------------------------------------------------------------|
| Claude Code        | `/plugin install openrunner --marketplace Open-Runner/OpenRunner`                                                | Auto-update'i bir kez açtıktan sonra otomatik: `/plugin`, **Marketplaces**, `openrunner` |
| Codex              | `codex plugin marketplace add Open-Runner/OpenRunner`, ardından `codex plugin add openrunner@openrunner`         | Otomatik                                                                                 |
| OpenCode           | `opencode plugin add 'github:Open-Runner/OpenRunner#main::path:plugins/openrunner'`                              | Otomatik                                                                                 |
| GitHub Copilot CLI | `copilot plugin marketplace add Open-Runner/OpenRunner`, ardından `copilot plugin install openrunner@openrunner` | `copilot plugin update openrunner`                                                       |
| Devin CLI          | `devin plugins install 'Open-Runner/OpenRunner#plugins/openrunner'`                                              | `devin plugins update openrunner`                                                        |
| Antigravity        | `agy plugin install https://github.com/Open-Runner/OpenRunner/tree/main/plugins/openrunner`                      | Kurulum komutunu yeniden çalıştırın                                                      |

## Resmi Runner ile Karşılaştırma

Boştaki bellek kullanımı AlmaLinux `arm64` üzerinde, aynı üç repository ile ölçüldü. Tablo, resmi runner'ın ([`actions/runner`, `2c08e0f`](https://github.com/actions/runner/commit/2c08e0f25a4a47d58d3b7a04f70bb13cd84861e6)) en düşük sonucunu OpenRunner'ın en yüksek sonucuyla karşılaştırır:

| Runner       | Servis | Süreç | Thread | Bellek (`Pss`) |
|--------------|--------|-------|--------|----------------|
| Resmi runner | 3      | 6     | 65     | 272.278 kB     |
| OpenRunner   | 1      | 1     | 1      | 8.156 kB       |

Test repository'sindeki 13 workflow iki runner'da da aynı sonuçları, çıktıları, maskelenmiş secret'ları ve annotation'ları verdi. Yöntem ve bütün sonuçlar [Performans Karşılaştırmaları](docs/benchmarks.tr.md) sayfasındadır.

## Dokümantasyon

| Kılavuz                                                                 | Konu                                                            |
|-------------------------------------------------------------------------|-----------------------------------------------------------------|
| [Hızlı Başlangıç](docs/getting-started.tr.md)                           | İndirmeden ilk job'a kadar                                      |
| [Kurulum](docs/installation.tr.md)                                      | Paketler, Homebrew, kurulum script'leri ve kaynaktan derleme    |
| [Yapılandırma](docs/configuration.tr.md)                                | `config.toml`, ortam değişkenleri, sınırlar ve proxy            |
| [CLI Referansı](docs/cli.tr.md)                                         | Bütün komutlar ve seçenekler                                    |
| [GitHub App ile Kayıt](docs/github-app.tr.md)                           | Sunucuda token yazmadan, GitHub'da seçilen repository'ler       |
| [Web Arayüzü ve MCP](docs/web-interface.tr.md)                          | Tarayıcıdan veya yapay zekâ istemcisinden yönetim               |
| [Çalışma Modları](docs/execution-modes.tr.md)                           | Job'ın çalıştığı yer: makine veya Docker                        |
| [Job Image'ları](docs/job-images.tr.md)                                 | Container job'ları için derleme araçları içeren hazır image'lar |
| [Güvenlik ve Hook'lar](docs/security-and-hooks.tr.md)                   | Fork pull request'leri, izinler, secret maskeleme ve hook'lar   |
| [Gözlemlenebilirlik ve Bakım](docs/observability-and-maintenance.tr.md) | Prometheus metrikleri, cache'ler, temizlik ve tanılama log'ları |
| [Güncelleme ve Sorun Giderme](docs/updating-and-troubleshooting.tr.md)  | Güncelleme, yeniden başlatma ve sık görülen sorunların çözümü   |
| [Runner Protokolü](docs/protocol.tr.md)                                 | GitHub ile runner arasındaki protokol                           |

## Geliştirme

Rust sürümü `rust-toolchain.toml` dosyasında sabittir. Kontroller ve release derlemeleri [Kurulum](docs/installation.tr.md) kılavuzunun "Kaynaktan Derleme" bölümünde anlatılır. `Makefile` varsayılan olarak `cargo gc` kullanır; `CARGO=cargo` ile yalnızca Cargo kullanılır.

```sh
make build CARGO=cargo   # workspace'i derler
make check CARGO=cargo   # lint'leri ve bütün testleri çalıştırır
```

## Lisans

OpenRunner, tercihinize göre [Apache License 2.0](LICENSE-APACHE) veya [MIT](LICENSE-MIT) lisansıyla kullanılabilir.

Aksini açıkça belirtmediğiniz sürece, bu projeye eklenmek üzere gönderdiğiniz her katkı, Apache-2.0 lisansındaki tanıma göre, ek bir koşul olmadan yukarıdaki iki lisansla lisanslanır.
