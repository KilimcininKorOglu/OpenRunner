# Gözlemlenebilirlik ve Bakım

OpenRunner, HTTP üzerinden Prometheus metrikleri sunar, açılışta yarım kalmış iş artıklarını temizler, ortak action/tool cache'lerini yönetir ve sistem servis loglarıyla bütünleşir.

## Prometheus `/metrics` Endpoint'i

`/metrics` üzerinde Prometheus `0.0.4` metin formatını açmak için `config.toml` içinde `metrics_listen` (veya `OPENRUNNER_METRICS_LISTEN`) tanımlayın:

```toml
metrics_listen = "127.0.0.1:9090"
```

Sunucu sınırları ve davranışı:

- HTTP/1.1 üzerinden `GET /metrics` isteklerine yanıt verir (`Content-Type: text/plain; version=0.0.4; charset=utf-8`).
- 5 saniye okuma timeout değeri ve 8 KiB en fazla header sınırı uygular.
- Bir reverse proxy veya yerel güvenlik duvarı arkasında değilse loopback (`127.0.0.1` veya `[::1]`) bağlaması önerilir.
- `metrics_listen` boş bırakıldığında veya tanımlanmadığında dinleyici tamamen kapalı kalır.

### Yayınlanan Metrikler

| Metrik                               | Tür       | Label'lar                                    | Açıklama                                                              |
|--------------------------------------|-----------|----------------------------------------------|-----------------------------------------------------------------------|
| `openrunner_registrations_connected` | `gauge`   | Yok                                          | Bağlı olan kayıt sayısı                                               |
| `openrunner_reconnects_total`        | `counter` | Yok                                          | Kayıtlar genelindeki toplam session veya poll yeniden bağlanma sayısı |
| `openrunner_jobs_running`            | `gauge`   | Yok                                          | Şu anda çalışan job sayısı                                            |
| `openrunner_jobs_total`              | `counter` | `result` (`succeeded`, `failed`, `canceled`) | Sonuca göre ayrılmış tamamlanan job toplamı                           |
| `openrunner_job_duration_seconds`    | `summary` | Yok (`_sum`, `_count`)                       | Tamamlanan job'ların saniye cinsinden çalışma süresi özeti            |
| `openrunner_lock_renew_errors_total` | `counter` | Yok                                          | Başarısız job lock yenileme denemesi toplamı                          |
| `openrunner_crash_cleanups_total`    | `counter` | Yok                                          | Açılış crash cleanup sırasında silinen eski artifakt toplamı          |

### Örnek Prometheus Scrape Yapılandırması

```yaml
scrape_configs:
  - job_name: openrunner
    static_configs:
      - targets: ["127.0.0.1:9090"]
```

## Açılışta Crash Cleanup

OpenRunner daemon'u job çalışırken beklenmedik biçimde durursa, kayıt sorgulamaları başlamadan önce açılış cleanup'ı çalışır:

1. `<data_dir>/pages` altında kalmış log yükleme bloklarını ve `<data_dir>/actions-cache/uploads` altındaki yarım yüklemeleri temizler. `<data_dir>/externals` altındaki `node20`, `node20_alpine` ve `node20_darwin` dizinlerini siler, çünkü artık hiçbir action bu runtime'ları kullanmaz. Silinemeyen bir dizin açılışta bir uyarı yazar.
2. `<data_dir>/registrations/` altındaki her kaydı tarar:
   - Kaydın etkin `execution_mode` ayarı `auto` veya `container` ise eski container'ları ve Docker ağlarını kaldırır.
   - `<data_dir>/work/<kayıt>` altındaki artık `_temp` klasörlerini ve çalışma dizinlerini temizler.
   - `execution_mode = "host"` olan kayıtlarda Docker sorgularını tamamen atlar; `auto` modunda ise Docker yokluğu uyarılarını bastırır.
3. Linux üzerinde servis `root` olarak çalışmıyorsa tool cache dizinini bir kez tarar. Başka bir kullanıcıya ait bir girdi bulursa `default_image` ile bir `docker run --rm --user 0` container'ı çalıştırır. Bu container tool cache dizinini `/__t` olarak mount eder ve bu girdileri servis kullanıcısına geri verir. Şu durumların her biri açılışta bir uyarı yazar: Docker yoktur, `default_image` boştur, container sıfırdan farklı bir exit code ile biter veya container'dan sonra bir girdi hâlâ başka bir kullanıcıya aittir. Bu onarım `openrunner_crash_cleanups_total` sayacına girmez.
4. Temizlenen toplam öğe sayısını `openrunner_crash_cleanups_total` metriğine ekler.

Tool cache'i büyük olan bir sunucuda bu adımlar dakikalar sürebilir. 2. adımın başladığı log'a yazılır. Web arayüzü, MCP server ve `/metrics` bu sırada da cevap verir ve her kayıt "başlıyor" durumunda görünür. Son adım bitene kadar iş alınmaz. Servisi durdurmak temizliğin bitmesini beklemez, temizlik sonraki açılışta yeniden yapılır. O sırada çalışan onarım container'ı işini bitirir ve kendini siler.

Servis çalışırken eklenen bir kayıt için 2. adım, kaydın sorgulamaları başlamadan önce çalışır. Bu adımda temizlenen öğeler de aynı metriğe eklenir. 1. ve 3. adım yalnızca açılışta çalışır, çünkü çalışan job'lar log bloklarını ve tool cache dizinini kullanır.

## Ortak Action ve Tool Cache

Aynı `data_dir` dizinini paylaşan tüm kayıtlar indirilen action'ları (`<data_dir>/cache/actions`) ve tool cache'leri (`<data_dir>/cache/tools`) ortak kullanır; böylece aynı host'taki çoklu kayıtlarda aynı dosyalar tekrar indirilmez.

- `cache_max_size` (`OPENRUNNER_CACHE_MAX_SIZE`, varsayılan `10 GiB`) ile sınırlandırılır.
- Tam sayı byte veya boyut metni (`KB`/`KIB`, `MB`/`MIB`, `GB`/`GIB`, `TB`/`TIB`) destekler.
- Kullanım `cache_max_size` sınırını aştığında OpenRunner bütçe içinde kalmak için en eski girdileri siler.
- Silinemeyen bir girdi toplam boyutta kalır ve silme işlemi sonraki girdiyle devam eder. Step debug log açıksa (`ACTIONS_STEP_DEBUG`) job logunda `cache entries could not be removed: <yollar>` debug satırı görünür.
- Container job'ları tool cache içine sahibi `root` olan girdiler yazabilir. OpenRunner bu girdileri servis kullanıcısına geri verir. Böylece silme işlemi bu girdileri de silebilir ([Tool Cache Sahipliği](execution-modes.tr.md#tool-cache-sahipligi) bölümüne bakın).

`actions/cache` ve benzeri araçların cache'leri bu dizinde değildir. Bu cache'ler GitHub'da veya [yerel cache sunucusu](configuration.tr.md#dependency-cachelerini-sunucuda-tutma) açıksa bu sunucuda durur. Yerel cache sunucusunun boyut sınırı ayrıdır.

## Docker Image'ları

OpenRunner, job başlamadan önce job'ın kullandığı her image'ın yeni bir sürümü olup olmadığını registry'ye sorar. Job container'ı, `services:` ve Docker action'larının image'ları buna dahildir. Yeni sürüm yoksa hiçbir şey indirilmez.

Yeni bir sürüm inince Docker eskisini tag'siz olarak saklar ve bu sürüm diskte yer kaplar. OpenRunner bu eski sürümü job'dan sonra siler:

- Yalnızca daha önce bir job'ın kullandığı image silinir. OpenRunner bir image'ı ilk kez kullanmadan önce diskte duran eski sürümler kalır.
- Hâlâ bir tag'i olan eski sürüm kalır.
- Docker, çalışan veya duran bir container'ın kullandığı image'ı silmeyi reddeder. OpenRunner, container içinde çalışan sonraki job'dan sonra yeniden dener.
- Servis log'u silinen her image'ı yazar. Job log'u değişmez.

`<data_dir>/job-images.json`, job'ların kullandığı image'ları tutar. OpenRunner, yeni sürümü çıkmamış bir image'ı uzun süre kullanılmasa da silmez. Böyle bir image'ı silmek için `docker image rm` komutunu kullanın.

## İş Geçmişi

`web_listen` tanımlıyken servis her işin adım log'larını, adım özetlerini ve kaydını `<data_dir>/history/` altında saklar. [Web arayüzü ve MCP server](web-interface.tr.md) işleri buradan okur. `web_listen` tanımlı değilse yeni işler saklanmaz. `--jitconfig` ile çalışan süreç geçmiş tutmaz.

- `history_max_days` (varsayılan `90`) ve `history_max_size` (varsayılan `5 GiB`) geçmişi sınırlar. Önce en eski işler silinir. Çalışan iş hiçbir zaman silinmez.
- Servis eski işleri açılışta, günde bir kez ve her işin sonunda siler. `web_listen` tanımlı değilken de bunu yapar.
- Secret'lar saklanan log'larda da GitHub'daki log'lardaki gibi maskelenir.

## Loglama ve Tanılama

`log_level`, servisin log'una hangi satırları yazacağını belirler. Her düzey, bu tabloda üstünde duran düzeylerin satırlarını da yazar. Varsayılan düzey `info`'dur.

| Düzey   | Satırlar                                                                                                                                  |
|---------|-------------------------------------------------------------------------------------------------------------------------------------------|
| `error` | Servisin vazgeçtiği işlemler, örneğin bir job, bir kayıt veya bir yeniden yükleme                                                         |
| `warn`  | Başarısız olan, ancak servisin yeniden denediği veya onsuz devam ettiği işlemler. GitHub'a başarısız olan ilk bağlantı bu düzeyde yazılır |
| `info`  | Her job'ın başlangıcı ve sonucu, GitHub bağlantısı, değişen ayarlar ve kayıtlar                                                           |
| `debug` | GitHub'dan gelen her mesajın numarası ve türü, sonraki başarısız bağlantı denemeleri ve job kilidinin başarısız yenilemeleri              |
| `trace` | Mesaj getirmeyen her sorgu ve job kilidinin başarılı yenilemeleri                                                                         |

`error` ve `warn` satırları standard error'a, diğer satırlar standard output'a yazılır. Hiçbir düzey token veya mesaj içeriği yazmaz. Bu ayar job log'larını ve diğer `openrunner` komutlarının çıktısını değiştirmez.

=== "Linux (`systemd`)"

    ```sh
    sudo journalctl -u openrunner -f
    sudo journalctl -u openrunner -n 200 --no-pager
    ```

=== "macOS (`LaunchAgent`)"

    ```sh
    tail -f "$HOME/Library/Logs/openrunner/openrunner.out.log" "$HOME/Library/Logs/openrunner/openrunner.err.log"
    ```

=== "Windows"

    ```powershell
    Get-Content C:\ProgramData\openrunner\logs\openrunner.log -Encoding UTF8 -Tail 200 -Wait
    ```

    Bütün satırlar bu dosyaya yazılır. Dosya 10 MiB olunca adı `openrunner.old.log` olur ve öncekinin yerini alır. Ardından yeni bir dosya başlar.

### JSON Biçimi

`log_format = "json"`, servis log'unun her satırını bir JSON nesnesi olarak yazar. Bu biçim Loki, Vector ve Elasticsearch gibi log toplayıcılar içindir. Varsayılan biçim `text`'tir. Değişiklik, yeniden başlatmadan sonraki satırda geçerli olur.

```json
{"timestamp":"2026-01-15T10:30:00.123Z","level":"info","registration":"repo-a","job":"build","message":"Running job: build"}
{"timestamp":"2026-01-15T10:31:42.456Z","level":"info","registration":"repo-a","job":"build","result":"Succeeded","message":"Job build completed with result: Succeeded"}
```

| Alan           | Değer                                                                                                                                         |
|----------------|-----------------------------------------------------------------------------------------------------------------------------------------------|
| `timestamp`    | Satırın milisaniyeli UTC zamanı                                                                                                               |
| `level`        | `error`, `warn`, `info`, `debug` veya `trace`                                                                                                 |
| `registration` | Kaydın adı. Servisin tamamıyla ilgili satırlarda bu alan yoktur                                                                               |
| `job`          | Job'ın adı. Bu alan yalnızca job'ın başlangıç ve sonuç satırlarında bulunur                                                                   |
| `result`       | Job'ın sonucu: `Succeeded`, `SucceededWithIssues`, `Failed`, `Canceled`, `Skipped` veya `Abandoned`. Bu alan yalnızca sonuç satırında bulunur |
| `message`      | Satırın metni. `text` biçimindeki metinle aynıdır, ancak başında kaydın adı yoktur                                                            |

Adımları başlamadan iptal edilen job için sonuç satırı yazılmaz.

Servis bu biçimi ancak ayarlarını okuduktan sonra kullanabilir. Config dosyası okunamazsa veya içinde geçersiz bir değer varsa servis bu hatayı düz metin olarak yazar ve durur.

`systemd` kullanılan sistemlerde aşağıdaki komut yalnızca JSON nesnelerini gösterir. `-o cat` seçeneği journal'ın ön ekini yazmaz. `_SYSTEMD_UNIT` filtresi, servis başlarken ve dururken `systemd`'nin yazdığı düz metin satırlarını göstermez. `-u openrunner` bu satırları da gösterir:

```sh
sudo journalctl _SYSTEMD_UNIT=openrunner.service -o cat -f
```

### Runner Tanılama Yüklemeleri

Bir workflow veya repository değişkeninde `ACTIONS_RUNNER_DEBUG` (`true`) açıldığında OpenRunner worker hata ayıklama günlüklerini toplar ve `Complete runner` adımında `Uploading runner diagnostic logs` ile `Completed runner diagnostic log upload` çıktıları eşliğinde bir zip arşivi yükler.
