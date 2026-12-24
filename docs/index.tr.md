# OpenRunner

OpenRunner, GitHub Actions (`github.com`) için Rust ile yazılmış açık kaynak bir self-hosted runner'dır.

Tek bir `openrunner` süreci birden fazla repository, organization ve enterprise kaydına eşzamanlı hizmet verir ve boşta beklerken çok az bellek kullanır.

## Temel Özellikler

- **Tek süreçte çoklu kayıt**: Aynı `data_dir` altında birden fazla repository, organization veya enterprise kaydı yapılandırıp hepsini tek bir service üzerinden çalıştırabilirsiniz.
- **Düşük boşta bellek tüketimi**: Tek thread'li Tokio runtime, az bağımlılık ve Linux'ta statik musl binary'leri kullanır. AlmaLinux arm64 üzerinde 3 kayıtla yapılan boşta bellek ölçümlerinde OpenRunner en çok 8156 kB `Pss`, resmi runner ise en az 272278 kB `Pss` kullandı. Bütün değerler [Performans Karşılaştırmaları](benchmarks.tr.md) sayfasındadır.
- **Hibrit çalışma (`auto`, `host`, `container`)**: Varsayılan `execution_mode = "auto"` modunda düz job'lar Docker gerekmeden doğrudan host üzerinde çalışır; `container:`, `services:`, Docker registry action veya Dockerfile action tanımlayan job'lar ise Docker mevcutsa container içinde çalışır.
- **Çoklu platform desteği**: Statik Linux binary'leri (`linux-x64` ve `linux-arm64`) ile Apple Silicon macOS binary'si (`darwin-arm64`) `minisign` imzalı olarak yayınlanır ve `openrunner update` sırasında doğrulanır.
- **`systemd` ve `LaunchAgent` kurulumları**: Kurulum script'leri (`deploy/install.sh` ve `deploy/install-macos.sh`) varsayılan olarak dry-run çalışır, `config.toml` dosyasını `0600` izniyle yazar, enforcing SELinux sistemlerde `bin_t` etiketini uygular ve atomik symlink yönetir.
- **Yerleşik gözlemlenebilirlik ve kontroller**: İsteğe bağlı Prometheus `/metrics` endpoint'i, kayıt bazında fork pull request reddi, ortak action ve tool cache boyut sınırı, açılışta crash temizliği ve job öncesi/sonrası hook script desteği sunar.
- **İsteğe bağlı web arayüzü ve MCP server**: İşleri canlı izleyebilir, log'ları okuyabilir, ayarları değiştirebilir, kayıt ekleyebilir ve güncelleme yükleyebilirsiniz. Bunları tarayıcıdan veya bir yapay zekâ istemcisinden yaparsınız. İkisi de varsayılan olarak kapalıdır ve yalnızca makinenin kendisini dinler.

## Desteklenen Platformlar

| Hedef               | Release Artifact'ı        | Servis Yöneticisi                         | Hibrit `auto` Davranışı                                                            |
|---------------------|---------------------------|-------------------------------------------|------------------------------------------------------------------------------------|
| Linux `x86_64`      | `openrunner-linux-x64`    | `systemd` (`deploy/install.sh`)           | Düz step'ler host üzerinde; `container:`/`services:`/Docker action'ları Docker ile |
| Linux `aarch64`     | `openrunner-linux-arm64`  | `systemd` (`deploy/install.sh`)           | Düz step'ler host üzerinde; `container:`/`services:`/Docker action'ları Docker ile |
| macOS Apple Silicon | `openrunner-darwin-arm64` | `LaunchAgent` (`deploy/install-macos.sh`) | Düz step'ler host üzerinde; `container:`/`services:`/Docker action'ları Docker ile |

## Dokümantasyon Haritası

| Kılavuz                                                            | Konu                                                                                                                            |
|--------------------------------------------------------------------|---------------------------------------------------------------------------------------------------------------------------------|
| [Hızlı Başlangıç](getting-started.tr.md)                           | İndirme, doğrulama, kurulum, kayıt ekleme ve ilk job'ı çalıştırma                                                               |
| [Kurulum](installation.tr.md)                                      | Release doğrulama, Linux `systemd`, macOS `LaunchAgent` ve kaynaktan build                                                      |
| [CLI Referansı](cli.tr.md)                                         | Komutlar, flag'ler, uyumluluk seçenekleri ve `ACTIONS_RUNNER_INPUT_*` değişkenleri                                              |
| [Yapılandırma](configuration.tr.md)                                | `config.toml`, `OPENRUNNER_*` environment override'ları, sınırlar, proxy ve HTTP ayarları                                       |
| [GitHub App ile Kayıt](github-app.tr.md)                           | Sunucuyu bir kez bağlama ve repolarını GitHub'da seçme; sunucuda token yazılmaz                                                 |
| [Web Arayüzü ve MCP](web-interface.tr.md)                          | İkisini açma, SSH tüneli ve reverse proxy, sayfalar, MCP tool'ları ve yapay zekâ istemcisi bağlamadan önce bilinmesi gerekenler |
| [Çalışma Modları](execution-modes.tr.md)                           | `auto`, `host` ve `container` modlarının host runtime ve Docker seçim kuralları                                                 |
| [Job Image'ları](job-images.tr.md)                                 | Sık kullanılan araçları içeren image'lar, dillere özel image'lar, tag'ler ve sabit sürümler                                     |
| [Güvenlik ve Hook'lar](security-and-hooks.tr.md)                   | Fork PR engelleme, dosya izinleri, secret maskeleme, TLS, sertleştirme ve job hook'ları                                         |
| [Gözlemlenebilirlik ve Bakım](observability-and-maintenance.tr.md) | Prometheus `/metrics`, açılış crash temizliği, ortak cache'ler ve tanılama logları                                              |
| [Güncelleme ve Sorun Giderme](updating-and-troubleshooting.tr.md)  | İmzalı `openrunner update`, servis yeniden başlatma ve yaygın hata çözümleri                                                    |
| [Performans Karşılaştırmaları](benchmarks.tr.md)                   | `actions/runner` ile yan yana bellek ve workflow karşılaştırmaları                                                              |
| [Runner Protokolü](protocol.tr.md)                                 | Kaynak referansları ve temizlenmiş kayıtlarla desteklenen wire protokolü                                                        |
