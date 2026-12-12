# OpenRunner

[English](README.md)

OpenRunner, GitHub Actions için Rust ile yazılmış açık kaynak bir self-hosted runner'dır.

OpenRunner, tek süreçten birçok kayıt için container tabanlı GitHub Actions job'larını çalıştırır.

## Hedefler

- Tek süreç, birçok repository, organization ve enterprise kaydına hizmet verir.
- Runner job beklerken az bellek kullanır.
- Her job yeni bir Docker container'ında çalışır. Job bitince container silinir.
- x64 ve arm64 üzerinde Linux.
- github.com.

## Test repository karşılaştırması

Boştaki bellek kullanımı ve workflow uyumluluğu AlmaLinux arm64 üzerinde resmi runner (`actions/runner`, commit `d1eb12d4b115c301201de27d667284e1a80f2ab5`) ile yan yana ölçüldü.

### Boşta bellek kullanımı

Bağlı ve boştayken `/proc/<pid>/smaps_rollup` ve `/proc/<pid>/status` üzerinden ölçüldü (OpenRunner metrics kapalı):

| Runner | Kayıt | Süreç | Thread | `Pss` (kB) | `Pss_Anon` (kB) | `Pss_File` (kB) | `Pss_Shmem` (kB) | `VmRSS` (kB) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Resmi `actions/runner` | 1 | 1 (`Runner.Listener`) | 19 | 93898 | 20756 | 55414 | 17728 | 99480 |
| OpenRunner | 3 | 1 | 1 | 5264 | 976 | 4288 | 0 | 5276 |

`Pss_Anon`, özel anonim bellek kullanımını gösterir. `Pss_File`, Linux page cache durumuna göre değişir.

### Test repository workflow'ları

Test repository üzerindeki 13 workflow'un tamamı iki runner'da da aynı sonuç (`conclusion`), çıktılar, secret maskesi (`***`) ve check-run annotation'larıyla tamamlandı. Aynı OpenRunner sürecindeki diğer iki kayıt da temel workflow'u geçti (`14.0s`, `success`).

| Workflow | Sonuç | OpenRunner süresi | Resmi runner süresi | Notlar |
| --- | --- | --- | --- | --- |
| `basic` | `success` | `15.0s` | `16.0s` | Environment, output, `PATH`, annotation'lar |
| `action` | `success` | `14.0s` | `15.0s` | Repository checkout arşivi ve dizini |
| `secrets` | `success` | `13.0s` | `14.0s` | Satır içi, env, çok satırlı ve `::add-mask::` maskeleme |
| `steps` | `success` | `77.0s` | `77.0s` | Adım sırası, `continue-on-error`, `always()` |
| Bağımlı job'lar (`needs`) | `success` | `19.0s` | `19.0s` | Job `needs` çıktıları ve sonuçları |
| `large-log` | `success` | `21.0s` | `19.0s` | Büyük çok satırlı log akışı bütünlüğü |
| `container` | `success` | `10.0s` | `12.0s` | Job container ortamı ve çalışması |
| `services` | `success` | `14.0s` | `16.0s` | Service container healthcheck ve ağ iletişimi |
| `docker-build` | `success` | `10.0s` | `14.0s` | Docker image build ve çalıştırma |
| Composite ve container action'lar | `success` | `23.0s` | `75.0s` | Tool cache, cache action, artifact, composite, Dockerfile, registry action |
| `cancel` | `cancelled` | `17.0s` | `30.0s` | Çalışma iptali ve `if: cancelled()` |
| `timeout` | `failure` | `71.0s` | `83.0s` | Adım timeout hatası, `failure()`, `always()`, atlanan `cancelled()` |
| `pull-request` | `success` | `10.0s` | `10.0s` | Pull request metadata ve checkout |

Davranış farkı oluşturmayan iki ortam farkı gözlendi: resmi runner registry container action'ları için ayrı bir pull adımı açarken OpenRunner çekmeyi adımın içinde yapar; resmi runner ise action çalışma zamanını yükseltirken bir Node deprecation uyarısı yazar.

## Gerçek repository karşılaştırması

AlmaLinux arm64 üzerinde gerçek bir Go servis repository'sinin workflow'ları resmi runner (`actions/runner`, commit `d1eb12d4b115c301201de27d667284e1a80f2ab5`) ile yan yana karşılaştırıldı:

| Workflow / Job | Sonuç | OpenRunner süresi | Resmi runner süresi | Doğrulanan sonuçlar |
| --- | --- | --- | --- | --- |
| CI / Format, vet, test ve build | `success` | `201.0s` (soğuk cache) | `167.0s` (sıcak cache) | Checkout, Go kurulumu ve cache kaydetme/geri yükleme, `gofmt`, `golangci-lint` (0 issue), `go vet`, unit testler ve binary build eşleşti; 0 annotation |
| CI / Image build | `success` | `45.0s` (soğuk katmanlar) | `24.0s` (sıcak katmanlar) | Checkout ve çok aşamalı Docker image build eşleşti; 0 annotation |
| Cleanup (dry run) / Caches | `success` | `9.0s` | `9.0s` | `actions/github-script` dry-run taraması (`scanned=5`, `deleted=0`, `kept=5`, `failed=0`) eşleşti |
| Cleanup (dry run) / Artifacts | `success` | `7.0s` | `8.0s` | `actions/github-script` dry-run taraması (`scanned=0`, `deleted=0`, `kept=0`, `failed=0`) eşleşti |

Notlar: OpenRunner ilk koşuda Go toolchain, linter ve Docker katman cache'lerini doldurdu; resmi runner ikinci koşuda bu sıcak cache'leri kullandı. Cleanup workflow'unda OpenRunner container içinde, resmi runner ise host üzerinde çalıştı.

## Kurulum

Statik Linux binary'leri (`openrunner-linux-x64` ve `openrunner-linux-arm64`), `SHA256SUMS` ve `.minisig` imzaları GitHub Releases sayfasında yayınlanır.

İndirilen binary'yi `sha256sum` ve `minisign` ile gömülü public key üzerinden doğrulayın:

```sh
minisign -Vm SHA256SUMS -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
sha256sum -c SHA256SUMS --ignore-missing
minisign -Vm openrunner-linux-x64 -P RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy
```

`openrunner` sistem kullanıcısını, `/etc/openrunner`, `/var/lib/openrunner/versions/<sürüm>/openrunner`, `/usr/local/bin/openrunner` symlink'ini ve `systemd` unit dosyasını (`deploy/openrunner.service`) `deploy/install.sh` ile kurun (varsayılan olarak dry-run çalışır, yazmak için `--apply` verin):

```sh
sudo deploy/install.sh --binary ./openrunner-linux-x64 --version <sürüm> --apply
```

SELinux enforcing çalışan sistemlerde `deploy/install.sh`, `systemd`'nin sürüm dizinindeki binary'leri çalıştırabilmesi için `<data_dir>/versions` dizinini `bin_t` olarak etiketler (`policycoreutils-python-utils` kuruluysa `semanage fcontext` ve `restorecon` ile kalıcı olarak, değilse `chcon` ile).

Bir veya daha fazla repository, organization ya da enterprise kaydı ekleyip servisi başlatın:

```sh
sudo -u openrunner openrunner configure --unattended --url <url> --token <token> --registration <ad>
sudo systemctl enable --now openrunner
```

## Yapılandırma

Ayarlar `/etc/openrunner/config.toml` dosyasında tutulur (yolu `OPENRUNNER_CONFIG` ile değiştirebilirsiniz). Her TOML key'i aynı adlı `OPENRUNNER_<AD>` environment variable'ı ile de verilir ve environment variable dosyayı ezer:

| Key | Environment variable | Amaç |
| --- | --- | --- |
| `data_dir` | `OPENRUNNER_DATA_DIR` | Kayıtlar, cache, iş dizinleri ve sürümler için veri dizini |
| `default_image` | `OPENRUNNER_DEFAULT_IMAGE` | `container:` vermeyen job'lar için varsayılan container image |
| `label` | `OPENRUNNER_LABEL` | Her kayda eklenen sistem label'ı |
| `log_level` | `OPENRUNNER_LOG_LEVEL` | En düşük log düzeyi (`error`, `warn`, `info`, `debug`, `trace`) |
| `cache_max_size` | `OPENRUNNER_CACHE_MAX_SIZE` | Ortak action ve tool cache sınırı (örneğin `10GB`) |
| `fork_pull_requests_disabled` | `OPENRUNNER_FORK_PULL_REQUESTS_DISABLED` | Fork pull request job'larını reddeden kayıt adları |
| `metrics_listen` | `OPENRUNNER_METRICS_LISTEN` | Prometheus `/metrics` için isteğe bağlı `ip:port` soket adresi |
| `update_url` | `OPENRUNNER_UPDATE_URL` | Release metadata sorguları için temel HTTPS URL |
| `bin_link` | `OPENRUNNER_BIN_LINK` | `openrunner update` komutunun değiştirdiği symlink yolu |

Kayıt başına container CPU ve bellek sınırları `[registrations.<ad>]` (`cpus`, `memory`) altında veya `OPENRUNNER_REGISTRATION_LIMITS` ile verilebilir. Komutlar: `openrunner configure`, `openrunner remove`, `openrunner run`, `openrunner update`.

## Güncelleme

`openrunner update` HTTPS üzerinden GitHub Releases'ı sorgular; `SHA256SUMS.minisig`, `SHA256SUMS`, binary `.minisig` imzasını gömülü public key ile ve ELF başlığını doğrular, `<data_dir>/versions/<sürüm>/openrunner` dosyasını yazar ve `bin_link` symlink'ini atomik değiştirir:

```sh
sudo openrunner update --check
sudo openrunner update
sudo openrunner update --version <sürüm>
```

Binary güncellendikten sonra çalışan servisi yeni sürüme geçirmek için yeniden başlatın (`sudo systemctl restart openrunner`).

## Repository yapısı

- `crates/openrunner-protocol/`: runner protokolünün istemcisi.
- `crates/openrunner/`: `openrunner` binary'si.
- `docs/protocol.tr.md`: self-hosted runner ile github.com arasındaki protokol. Her bilginin kaynağı ve kaydedilmiş trafiği yanında verilir.
- `tests/fixtures/protocol/`: GitHub ile iki runner istemcisi arasında kaydedilmiş protokol trafiği. Her istek ve cevabı için bir JSON dosyası vardır. Secret'lar, hesap adları ve ID'ler sahte değerlerle değiştirilmiştir.
- `tools/capture/`: kaydedilmiş trafiği temizleyip bu fixture'lara çeviren ve kaydedilmiş hiçbir değerin herkese açık bir dosyaya girmediğini kontrol eden araçlar. Ayrıntılar için [tools/capture/README.md](tools/capture/README.md) dosyasına bakın.

## Build

Rust toolchain'i `rust-toolchain.toml` dosyasında sabitlenmiştir.

- `make check`: biçim kontrolü, clippy, testler, cyclomatic complexity sınırı ve capture araçlarının kontrolleri. `lizard`, `uv` ve `pyright` komutları kurulu olmalıdır.
- `make musl`: x64 ve arm64 Linux için statik release binary'leri. `cargo-zigbuild` ve `tools/icu/build.sh` içindeki `zig_pin` değerinin adlandırdığı zig sürümü gerekir. Bu zig, Python `ziglang` paketiyle kurulur: `uv tool install ziglang==<zig_pin>`. Başka bir zig derlemeyi durdurur, çünkü yeni zig sürümlerinin musl hedeflerine verdiği malloc boşaltılan belleği geri kullanmaz ve runner'ın belleği her job'da büyür. Paketi taşıyan başka bir python'u `ZIG_PYTHON` ile verebilirsiniz.

## Lisans

OpenRunner şu iki lisanstan biriyle lisanslanmıştır, seçim sizindir:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

Aksini açıkça belirtmediğiniz sürece, bu projeye eklenmek üzere gönderdiğiniz her katkı, Apache-2.0 lisansındaki tanıma göre, ek bir koşul olmadan yukarıdaki iki lisansla lisanslanır.
