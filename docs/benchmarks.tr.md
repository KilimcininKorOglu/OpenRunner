# Performans Karşılaştırmaları

Boştaki bellek kullanımı ve workflow uyumluluğu AlmaLinux arm64 üzerinde resmi runner (`actions/runner`) ile yan yana ölçüldü. Her bölüm, ölçümde kullanılan commit'i belirtir.

## Boşta Bellek Kullanımı

İki runner da aynı makinede aynı üç repository'ye hizmet verdi ve sırayla ölçüldü. Resmi runner (commit `2c08e0f25a4a47d58d3b7a04f70bb13cd84861e6`) her repository için ayrı bir kurulum ve ayrı bir servis ister. Her servis iki süreç çalıştırır: bir Node.js servis süreci ve `Runner.Listener`. OpenRunner üç kayda tek süreçten hizmet verir. Ölçüm sırasında metrics, web arayüzü ve MCP kapalıydı.

Değerler, her runner'ın bütün süreçlerinin toplamıdır. Bütün kayıtlar bağlandıktan ve boşta en az 60 saniye bekledikten sonra `/proc/<pid>/smaps_rollup` ve `/proc/<pid>/status` üzerinden okundu:

| Runner                 | Başlangıçta page cache | Süreç | Thread | `Pss` (kB) | `Pss_Anon` (kB) | `Pss_File` (kB) | `Pss_Shmem` (kB) | `VmRSS` (kB) |
|------------------------|------------------------|-------|--------|------------|-----------------|-----------------|------------------|--------------|
| Resmi `actions/runner` | Boşaltıldı             | 6     | 65     | 272278     | 104336          | 115754          | 52190            | 299072       |
| Resmi `actions/runner` | Boşaltıldı             | 6     | 64     | 282311     | 103168          | 126806          | 52334            | 314728       |
| Resmi `actions/runner` | Korundu                | 6     | 68     | 406180     | 102580          | 251845          | 51754            | 462164       |
| Resmi `actions/runner` | Korundu                | 6     | 68     | 403052     | 103200          | 248083          | 51758            | 449680       |
| OpenRunner             | Boşaltıldı             | 1     | 1      | 5312       | 1060            | 4252            | 0                | 5324         |
| OpenRunner             | Boşaltıldı             | 1     | 1      | 5260       | 1040            | 4220            | 0                | 5272         |
| OpenRunner             | Korundu                | 1     | 1      | 8156       | 1064            | 7092            | 0                | 8168         |
| OpenRunner             | Korundu                | 1     | 1      | 5064       | 1068            | 3996            | 0                | 5076         |
| OpenRunner             | Korundu                | 1     | 1      | 6204       | 1044            | 5160            | 0                | 6216         |

Resmi runner'ın en düşük `Pss` değeri, OpenRunner'ın en yüksek `Pss` değerinin 33 katıdır. Node.js servis süreçleri sayılmadığında üç `Runner.Listener` süreci tek başına 202547 ile 273037 kB arasında `Pss` kullandı.

`Pss_Anon`, özel anonim bellek kullanımını gösterir. `Pss_File`, Linux page cache durumuna göre değişir.

## Test Repository Workflow'ları

Bu bölüm `actions/runner` commit `d1eb12d4b115c301201de27d667284e1a80f2ab5` ile ölçüldü. Test repository üzerindeki 13 workflow'un tamamı iki runner'da da aynı sonuç (`conclusion`), çıktılar, secret maskesi (`***`) ve check-run annotation'larıyla tamamlandı. Aynı OpenRunner sürecindeki diğer iki kayıt da temel workflow'u geçti (`14.0s`, `success`).

| Workflow                          | Sonuç       | OpenRunner süresi | Resmi runner süresi | Notlar                                                                     |
|-----------------------------------|-------------|-------------------|---------------------|----------------------------------------------------------------------------|
| `basic`                           | `success`   | `15.0s`           | `16.0s`             | Environment, output, `PATH`, annotation'lar                                |
| `action`                          | `success`   | `14.0s`           | `15.0s`             | Repository checkout arşivi ve dizini                                       |
| `secrets`                         | `success`   | `13.0s`           | `14.0s`             | Satır içi, env, çok satırlı ve `::add-mask::` maskeleme                    |
| `steps`                           | `success`   | `77.0s`           | `77.0s`             | Adım sırası, `continue-on-error`, `always()`                               |
| Bağımlı job'lar (`needs`)         | `success`   | `19.0s`           | `19.0s`             | Job `needs` çıktıları ve sonuçları                                         |
| `large-log`                       | `success`   | `21.0s`           | `19.0s`             | Büyük çok satırlı log akışı bütünlüğü                                      |
| `container`                       | `success`   | `10.0s`           | `12.0s`             | Job container ortamı ve çalışması                                          |
| `services`                        | `success`   | `14.0s`           | `16.0s`             | Service container healthcheck ve ağ iletişimi                              |
| `docker-build`                    | `success`   | `10.0s`           | `14.0s`             | Docker image build ve çalıştırma                                           |
| Composite ve container action'lar | `success`   | `23.0s`           | `75.0s`             | Tool cache, cache action, artifact, composite, Dockerfile, registry action |
| `cancel`                          | `cancelled` | `17.0s`           | `30.0s`             | Çalışma iptali ve `if: cancelled()`                                        |
| `timeout`                         | `failure`   | `71.0s`           | `83.0s`             | Adım timeout hatası, `failure()`, `always()`, atlanan `cancelled()`        |
| `pull-request`                    | `success`   | `10.0s`           | `10.0s`             | Pull request metadata ve checkout                                          |

Davranış farkı oluşturmayan iki ortam farkı gözlendi: resmi runner registry container action'ları için ayrı bir pull adımı açarken OpenRunner çekmeyi adımın içinde yapar; resmi runner ise action çalışma zamanını yükseltirken bir Node deprecation uyarısı yazar.

## Gerçek Go Servis Repository Karşılaştırması

AlmaLinux arm64 üzerinde gerçek bir Go servis repository'sinin workflow'ları resmi runner (`actions/runner`, commit `d1eb12d4b115c301201de27d667284e1a80f2ab5`) ile yan yana karşılaştırıldı:

| Workflow / Job                  | Sonuç     | OpenRunner süresi         | Resmi runner süresi       | Doğrulanan sonuçlar                                                                                                                                    |
|---------------------------------|-----------|---------------------------|---------------------------|--------------------------------------------------------------------------------------------------------------------------------------------------------|
| CI / Format, vet, test ve build | `success` | `201.0s` (soğuk cache)    | `167.0s` (sıcak cache)    | Checkout, Go kurulumu ve cache kaydetme/geri yükleme, `gofmt`, `golangci-lint` (0 issue), `go vet`, unit testler ve binary build eşleşti; 0 annotation |
| CI / Image build                | `success` | `45.0s` (soğuk katmanlar) | `24.0s` (sıcak katmanlar) | Checkout ve çok aşamalı Docker image build eşleşti; 0 annotation                                                                                       |
| Cleanup (dry run) / Caches      | `success` | `9.0s`                    | `9.0s`                    | `actions/github-script` dry-run taraması (`scanned=5`, `deleted=0`, `kept=5`, `failed=0`) eşleşti                                                      |
| Cleanup (dry run) / Artifacts   | `success` | `7.0s`                    | `8.0s`                    | `actions/github-script` dry-run taraması (`scanned=0`, `deleted=0`, `kept=0`, `failed=0`) eşleşti                                                      |

Notlar: OpenRunner ilk koşuda Go toolchain, linter ve Docker katman cache'lerini doldurdu; resmi runner ikinci koşuda bu sıcak cache'leri kullandı. Cleanup workflow'unda OpenRunner container içinde, resmi runner ise host üzerinde çalıştı.
