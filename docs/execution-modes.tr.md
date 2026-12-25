# Çalışma Modları

OpenRunner, job'ların doğrudan host üzerinde mi yoksa Docker container'ları içinde mi çalışacağını `execution_mode` (`auto`, `host` veya `container`) ayarıyla yönetir.

## Mod Özeti

- **`auto` (varsayılan)**: Host çalışma modunda başlar; böylece düz job'lar Linux (`x64`/`arm64`), Apple Silicon macOS (`arm64`) veya Windows (`x64`/`arm64`) üzerinde Docker gerekmeden doğal olarak çalışır. Job bir `container:`, `services:`, Docker registry action veya Dockerfile action adımı kullanıyorsa OpenRunner işi Docker üzerinden yürütür.
- **`host`**: Tüm job'ları host üzerinde zorlar ve Docker kullanımını yasaklar. `container:` veya `services:` tanımlayan job'lar `Initialize containers` adımında hata verir; Docker/Dockerfile action adımları açık bir hata döndürür.
- **`container`**: Job'ları her zaman bir Docker container içinde çalıştırır. Job `container:` tanımlamıyorsa `default_image` (varsayılan olarak `full` [job image'ı](job-images.tr.md)) başlatılır ve work, workspace, temp, actions, tool cache ve externals dizinleri container içine mount edilir.

## Karar Matrisi

| Job Tanımı                                      | `execution_mode = "auto"`                                                      | `execution_mode = "host"`                                                                                                           | `execution_mode = "container"`                           |
|-------------------------------------------------|--------------------------------------------------------------------------------|-------------------------------------------------------------------------------------------------------------------------------------|----------------------------------------------------------|
| Düz step'ler ve JavaScript/composite action'lar | Doğrudan host üzerinde çalışır                                                 | Doğrudan host üzerinde çalışır                                                                                                      | `default_image` container içinde çalışır                 |
| `container:` tanımlı job                        | Docker container moduna yükseltilir                                            | `Initialize containers` adımında reddedilir                                                                                         | Belirtilen container içinde çalışır                      |
| `services:` tanımlı job (`container:` yok)      | Ortak Docker ağı üzerinde `default_image` + service container'ları ile çalışır | `Initialize containers` adımında reddedilir                                                                                         | `default_image` + service container'ları ile çalışır     |
| Docker registry veya Dockerfile action          | `docker build` / `docker run` ile çalışır                                      | Reddedilir (Linux'ta `Container action is disabled in host execution mode`, macOS'ta `Container action is only supported on Linux`) | Docker socket üzerinden sibling container olarak çalışır |

Container veya service kullanan job'larda açılan tüm container'lar ve job'a özel Docker ağları job bitince temizlenir.

!!! note "macOS container davranışı"
    `auto` modunda macOS düz job'ları `darwin-arm64` Node.js paketiyle doğrudan çalıştırır. `container:`, `services:` ve Docker action'larını `docker` CLI ile çalıştırır, bu yüzden bu job'lar için Mac'te çalışan bir Docker gerekir. `host` modunda `Initialize containers` adımı `Container operations are only supported on Linux runners` hatası, Docker action adımı ise `Container action is only supported on Linux` hatası verir.

!!! note "Windows container davranışı"
    Windows düz job'ları makinenin üzerinde çalıştırır. `container:`, `services:` ve Docker action'larını her modda aynı iki hatayla reddeder. Docker kurulu olsa da sonuç değişmez. `execution_mode = "container"` ayarıyla her job hata verir, bu yüzden `auto` veya `host` kullanın. Bir `run` adımı `docker` komutunu kendisi çağırabilir.

## Docker Olmayan Makinelerde Çalıştırma

Host üzerinde Docker kurulu değilse:

- Varsayılan `execution_mode = "auto"` ayarını bırakın veya `execution_mode = "host"` tanımlayın.
- Tüm kayıtlar `host` modundaysa açılıştaki crash cleanup Docker sorgusu yapmaz; `auto` modunda ise Docker yokluğunu sessizce atlar.
- `container:`, `services:` veya Docker action içermeyen tüm job'lar Docker olmadan host üzerinde çalışır.
- Yalnız gerçekten container isteyen bir job geldiğinde `PATH` içinde `docker` bulunamadığı raporlanır.

## Host Job'larında `sudo`

Host job'ları `openrunner` kullanıcısıyla çalışır. Kurulan `systemd` unit'i altında `sudo` başarısız olur ve `/usr` gibi sistem yolları salt okunurdur. Bu yüzden host üzerinde paket kuran adımlar başarısız olur. `sudo` izni için kurulumu `deploy/install.sh --host-sudo` ile yapın ([Host Job'larında `sudo`](installation.tr.md#host-joblarnda-sudo) bölümüne bakın) veya bu job'ları container içinde çalıştırın.

## Host Job'larında Açık Dosya Sınırı

`systemd` ve `launchd` servisleri düşük bir soft limit ile başlatır (açık dosya için 1024 ve 256). OpenRunner açılışta kendi soft limit değerini hard limit değerine yükseltir. macOS'ta bu değer en çok 10240 olur. Host job'ları bu değeri devralır. Linux'ta job'lara daha az veya daha çok dosya vermek için unit'in bir drop-in dosyasında `LimitNOFILE=` ayarlayın. Container'ların sınırları Docker daemon'dan gelir.

## Host Job'larından Kalan Process'ler

Job'ın sonunda `Complete job` adımı `Cleaning up orphan processes` satırını yazar. Ardından job'ın host üzerinde başlattığı ve hâlâ çalışan programları kapatır, örneğin arka planda kalan bir test sunucusunu. İptal edilen job'larda da aynısı olur. Log, kapatılan her programı `Terminate orphan process: pid (<pid>) (<ad>)` satırıyla gösterir. OpenRunner her job'a `RUNNER_TRACKING_ID` ortam değişkeninde ayrı bir kimlik verir ve yalnızca bu kimliği taşıyan process'leri kapatır. Bu yüzden başka job'ların programları çalışmaya devam eder.

Bir programın job'dan sonra da çalışması için programı boş kimlikle başlatın:

```yaml
- run: RUNNER_TRACKING_ID="" ./server > server.log 2>&1 &
```

macOS, `/bin/bash` ve `/bin/sleep` gibi kendi programlarının ortam değişkenlerini göstermez. OpenRunner bu programları bulamaz ve bu programlar çalışmaya devam eder.

## Tool Cache Sahipliği

Container job'ları ortak tool cache dizinini `/__t` olarak mount eder. `ubuntu:24.04` gibi image'lar `root` olarak çalışır. Bu yüzden `actions/setup-go` gibi action'lar cache içine sahibi `root` olan girdiler yazar. Linux üzerinde servis `root` olarak çalışmıyorsa `Stop containers` adımı job container'ını silmeden önce bu girdileri servis kullanıcısına geri verir. Adım `Restore tool cache owner: /__t` satırını yazar ve job container'ında `root` olarak `find "$1" ! -user "$2" -exec chown -h "$2:$3" {} +` komutunu çalıştırır. Sıfırdan farklı exit code bir uyarıdır ve job'ı başarısız yapmaz. Durmuş bir servisin bıraktığı girdileri açılıştaki crash cleanup onarır ([Açılışta Crash Cleanup](observability-and-maintenance.tr.md#aclsta-crash-cleanup) bölümüne bakın).

## Otomatik Node.js `externals` Yönetimi

OpenRunner, JavaScript action veya `.js` hook çalıştırırken sabitlenmiş Node.js runtime paketlerini `<data_dir>/externals` altına otomatik indirir ve doğrular:

| Çalışma Hedefi                            | `externals` Dizini | Mimari / Libc                                                                       |
|-------------------------------------------|--------------------|-------------------------------------------------------------------------------------|
| Linux `glibc` host veya container         | `node24`           | Resmi Linux `x64` / `arm64` glibc paketi                                            |
| Linux `musl` (Alpine) host veya container | `node24_alpine`    | Linux `x64` / `arm64` musl paketi (`arm64` için sabitlenmiş `libgcc_s.so.1` içerir) |
| Apple Silicon macOS host                  | `node24_darwin`    | Resmi macOS `darwin-arm64` paketi                                                   |
| Windows host                              | `node24`           | Resmi Windows `x64` / `arm64` paketi                                                |

OpenRunner `musl` ile `glibc` ayrımı için host'ta veya çalışan container'da `/lib/ld-musl-*.so.1` dosyasını arar. İndirilen paketlerin SHA-256 özetini doğrular ve paketleri `<data_dir>/externals/<dizin>` altında saklar.

Bütün JavaScript action'ları Node.js 24 ile çalışır. `action.yml` dosyasında `node12`, `node16` veya `node20` yazan bir action da Node.js 24 ile çalışır ve hiçbir değişken eski bir sürümü seçemez. Böyle bir action hata verirse action'ın daha yeni bir sürümünü kullanın.

JavaScript action'larında V8 Maglev derleyicisini kapatmak için workflow'da veya servis ortamında `ACTIONS_RUNNER_DISABLE_NODE_MAGLEV` değerini `true` yapın.

## Kayıt Bazında Mod Karıştırma

Hassas veya herkese açık repository'leri container izolasyonuna alıp güvenilir iç repository'leri host üzerinde hızlı çalıştırabilirsiniz:

```toml
execution_mode = "auto"

[registrations.public-ci]
execution_mode = "container"
cpus = 2
memory = "4GB"

[registrations.trusted-deploy]
execution_mode = "host"
```
