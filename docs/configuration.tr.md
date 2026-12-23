# Yapılandırma

OpenRunner ayarları bir TOML yapılandırma dosyasından ve environment variable'lardan okur.

## Dosya Yolu ve Öncelik Sırası

- **Linux (`systemd`) varsayılanı**: `/etc/openrunner/config.toml`
- **macOS (`LaunchAgent`) varsayılanı**: `$HOME/.config/openrunner/config.toml` (`OPENRUNNER_CONFIG` ile verilir)
- **Özel yol**: `OPENRUNNER_CONFIG=/yol/config.toml` ayarlayın

Config dosyası yoksa (ve `OPENRUNNER_CONFIG` özellikle bulunmayan bir dosyaya işaret edilmediyse) OpenRunner yerleşik varsayılanlarla çalışır. Bilinmeyen TOML key'leri yok sayılır; böylece daha yeni bir sürüme ait config dosyaları sorunsuz yüklenir.

Her TOML key'i `OPENRUNNER_<KEY>` biçimindeki büyük harfli environment variable ile geçersiz kılınabilir. Environment variable her zaman TOML dosyasına göre önceliklidir.

## Genel Ayarlar

| TOML Key                      | Environment Variable                     | Varsayılan                                                           | Geçerli Değerler ve Kısıtlamalar                                                                                                                                                                                 |
|-------------------------------|------------------------------------------|----------------------------------------------------------------------|------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `data_dir`                    | `OPENRUNNER_DATA_DIR`                    | `/var/lib/openrunner`                                                | `versions/`, `registrations/`, `work/`, `cache/` (`actions/` ve `tools/`), `externals/`, `history/` ve `pages/` dizinlerini tutan mutlak yol (`deploy/install-macos.sh` `$HOME/.local/share/openrunner` ayarlar) |
| `execution_mode`              | `OPENRUNNER_EXECUTION_MODE`              | `auto`                                                               | `auto`, `host` veya `container`                                                                                                                                                                                  |
| `default_image`               | `OPENRUNNER_DEFAULT_IMAGE`               | `ubuntu:24.04`                                                       | `container:` içermeyen `container`-modu veya yalnız servis tanımlı job'ların image'ı; boş, boşluklu, tırnaklı veya `-` ile başlayan değer reddedilir                                                             |
| `label`                       | `OPENRUNNER_LABEL`                       | `openrunner`                                                         | Kayıtlara eklenen sistem label'ı; en fazla 256 UTF-16 birimi, virgül ve kenar boşluğu içeremez                                                                                                                   |
| `log_level`                   | `OPENRUNNER_LOG_LEVEL`                   | `info`                                                               | `error`, `warn`, `info`, `debug` veya `trace`                                                                                                                                                                    |
| `log_format`                  | `OPENRUNNER_LOG_FORMAT`                  | `text`                                                               | `text` veya [her satırı bir JSON nesnesi](observability-and-maintenance.tr.md#json-bicimi) olarak yazan `json`                                                                                                   |
| `cache_max_size`              | `OPENRUNNER_CACHE_MAX_SIZE`              | `10 GiB`                                                             | Negatif olmayan byte tam sayısı veya boyut metni (`B`, `KB`/`KIB`, `MB`/`MIB`, `GB`/`GIB`, `TB`/`TIB`)                                                                                                           |
| `max_concurrent_jobs`         | `OPENRUNNER_MAX_CONCURRENT_JOBS`         | `0`                                                                  | Bütün kayıtlar birlikte sayılınca sunucuda aynı anda en fazla kaç job'ın çalışacağı; `0`: [sınır yok](#sunucudaki-job-saysn-snrlama)                                                                             |
| `min_free_disk`               | `OPENRUNNER_MIN_FREE_DISK`               | `0`                                                                  | [Yeni job için gereken](#sunucudaki-job-saysn-snrlama) boş disk alanı, `cache_max_size` ile aynı biçimde; `0` denetimi kapatır                                                                                   |
| `fork_pull_requests_disabled` | `OPENRUNNER_FORK_PULL_REQUESTS_DISABLED` | `[]`                                                                 | TOML içinde kayıt adı dizisi veya env içinde virgülle ayrılmış liste (boş env listeyi temizler)                                                                                                                  |
| `metrics_listen`              | `OPENRUNNER_METRICS_LISTEN`              | Kapalı                                                               | `ip:port` soket adresi (örneğin `127.0.0.1:9090` veya `[::1]:9100`); boş değer `/metrics`'i kapatır                                                                                                              |
| `web_listen`                  | `OPENRUNNER_WEB_LISTEN`                  | Kapalı                                                               | [Web arayüzü ve MCP server](web-interface.tr.md) için loopback `ip:port` adresi, örneğin `127.0.0.1:8090`; giriş bilgisi veya MCP token'ı gerekir; boş değer ikisini de kapatır                                  |
| `web_url`                     | `OPENRUNNER_WEB_URL`                     | Yok                                                                  | Web arayüzünün önündeki reverse proxy'nin yol içermeyen `https://` adresi                                                                                                                                        |
| `web_admin_user`              | `OPENRUNNER_WEB_ADMIN_USER`              | Yok                                                                  | Web arayüzünün kullanıcı adı                                                                                                                                                                                     |
| `web_admin_password_hash`     | `OPENRUNNER_WEB_ADMIN_PASSWORD_HASH`     | Yok                                                                  | [`openrunner web-password`](cli.tr.md#openrunner-web-password) komutunun yazdığı değer                                                                                                                           |
| `mcp_token_hash`              | `OPENRUNNER_MCP_TOKEN_HASH`              | Yok                                                                  | [`openrunner mcp-token`](cli.tr.md#openrunner-mcp-token) komutunun yazdığı değer                                                                                                                                 |
| `history_max_days`            | `OPENRUNNER_HISTORY_MAX_DAYS`            | `90`                                                                 | Biten bir işin [iş geçmişinde](observability-and-maintenance.tr.md#is-gecmisi) kalacağı gün sayısı, `1` ile `36500` arası                                                                                        |
| `history_max_size`            | `OPENRUNNER_HISTORY_MAX_SIZE`            | `5 GiB`                                                              | İş geçmişinin boyut sınırı, `cache_max_size` ile aynı biçimde                                                                                                                                                    |
| `reported_version`            | `OPENRUNNER_REPORTED_VERSION`            | `"3.0.0"`                                                            | Protokol kayıt isteklerinde bildirilen `MAJOR.MINOR.PATCH` sürüm değeri                                                                                                                                          |
| `auto_update`                 | `OPENRUNNER_AUTO_UPDATE`                 | `false`                                                              | `true` veya `false`; `true` [yeni sürümleri otomatik yükler](updating-and-troubleshooting.tr.md#otomatik-guncelleme)                                                                                             |
| `update_url`                  | `OPENRUNNER_UPDATE_URL`                  | `https://api.github.com/repos/KilimcininKorOglu/OpenRunner/releases` | Query veya fragment içermeyen temel `https://` URL'si                                                                                                                                                            |
| `bin_link`                    | `OPENRUNNER_BIN_LINK`                    | `/usr/local/bin/openrunner`                                          | `openrunner update` komutunun değiştirdiği kök olmayan mutlak symlink yolu (`deploy/install-macos.sh` `$HOME/.local/bin/openrunner` ayarlar)                                                                     |

## Kayıt Bazlı Geçersiz Kılmalar

`config.toml` içinde `[registrations.<ad>]` bölümleri kullanarak belirli kayıtlar için container CPU/bellek sınırları veya `execution_mode` değeri tanımlayabilirsiniz:

```toml
[registrations.repo-a]
execution_mode = "host"

[registrations.org-ci]
execution_mode = "container"
cpus = 2
memory = "4GB"
```

Kaynak sınırı kuralları:

- `cpus`: Pozitif tam sayı, ondalık sayı veya sayı metni (`docker create --cpus` parametresine aktarılır).
- `memory`: Birim son ekli pozitif sayı (`B`, `K`/`KB`/`KIB`, `M`/`MB`/`MIB`, `G`/`GB`/`GIB`, `T`/`TB`/`TIB`; `docker create --memory` parametresine aktarılır).
- `execution_mode`: `auto`, `host` veya `container`.

TOML yerine environment variable kullanırken:

- `OPENRUNNER_REGISTRATION_LIMITS="<kayıt>:cpus=<n>;memory=<boyut>,<kayıt2>:memory=<boyut>"`
- `OPENRUNNER_REGISTRATION_EXECUTION_MODES="<kayıt>=<auto|host|container>,<kayıt2>=host"`

Bu environment variable'lar tanımlandığında TOML içindeki ilgili kayıt ayarlarının tamamını ezer (boş değer eşlemeyi temizler).

## Sunucudaki Job Sayısını Sınırlama

İki ayar, servisin yeni job alıp almayacağını belirler. İkisi de varsayılan olarak kapalıdır:

```toml
max_concurrent_jobs = 2
min_free_disk = "10GB"
```

- **`max_concurrent_jobs`** bütün sunucu için tek bir sınırdır. Bütün kayıtların job'ları birlikte sayılır. Değer `2` ise ve 46 kayıt varsa aynı anda iki job çalışır, diğerleri bekler. Sınır yoksa her kayıt aynı anda bir job çalıştırır.
- **`min_free_disk`**, bir diskteki boş alan bu değerin altındayken yeni job alınmasını durdurur. Servis, `data_dir` dizininin diskine ve Docker'ın image'ları tuttuğu diske bakar. Docker yanıt vermezse yalnızca `data_dir` dizininin diskine bakılır. Diskler 5 saniyede bir ve her job'dan önce denetlenir. Çalışan job'lar devam eder. Servis yer açmak için hiçbir şey silmez.

Beklemesi gereken job GitHub kuyruğunda kalır:

- GitHub job'ı **Queued** olarak gösterir. GitHub, [24 saatten uzun süre kuyrukta kalan](https://docs.github.com/en/actions/reference/limits) job'ı sonlandırır.
- 30 saniyeden uzun bekleyen kayıt bağlantısını kapatır. GitHub bu kaydı yaklaşık bir dakika sonra **Offline** gösterir. Yeni job çalışabilecek duruma gelince kayıt yeniden bağlanır ve bekleyen job'ı birkaç saniye içinde alır. Böyle her beklemede, job çalıştırmayan her kayıt GitHub'a birkaç kısa istek gönderir.
- Kayıt bir organization veya enterprise için yapıldıysa GitHub job'ı aynı label'lara sahip, boştaki başka bir runner'a verebilir.
- Farklı kayıtların bekleyen job'ları arasında belirli bir sıra yoktur.
- [`openrunner status`](cli.tr.md#openrunner-status), web arayüzü ve MCP server bekleyen kayıtları ve nedenini gösterir. Boş alanı yetersiz olan disk servis log'una da yazılır.

İki ayarı da yeniden başlatmadan değiştirebilirsiniz, örneğin [`openrunner set`](cli.tr.md#openrunner-set) ile. Sınırı düşürmek çalışan bir job'ı durdurmaz.

## Değişiklikleri Çalışan Servise Uygulama

Çalışan servis config dosyasını 5 saniyede bir denetler. Değişen dosyayı, dosya bir saniye boyunca aynı kaldığında okur. Değişikliği hemen uygulamak için [`openrunner reload`](cli.tr.md#openrunner-reload) komutunu çalıştırın. [`openrunner set`](cli.tr.md#openrunner-set) bir ayarı tek adımda değiştirir ve uygular.

- **Yeniden başlatmadan uygulananlar**: `default_image`, `execution_mode`, `fork_pull_requests_disabled`, `max_concurrent_jobs`, `min_free_disk`, `cache_max_size`, `history_max_days`, `history_max_size`, `log_level`, `log_format`, `auto_update`, `update_url`, `web_url`, `web_admin_user`, `web_admin_password_hash`, `mcp_token_hash` ve bütün `[registrations.<ad>]` bölümleri. Yeniden yüklemeden sonra başlayan job'lar yeni değerleri kullanır. Çalışan job başladığı değerlerle biter. Yalnızca ortak `cache_max_size` sınırı çalışan job'lar için de geçerli olur. Değişen `log_level` veya `log_format`, servis log'unun sonraki satırından itibaren geçerlidir. `auto_update` açılınca servis yeni sürüm olup olmadığına hemen bakar. Değişen `update_url`, sonraki sürüm denetiminde ve sonraki güncellemede kullanılır. Kullanıcı adı veya şifre değişince web arayüzünün bütün oturumları kapanır.
- **Yeniden başlatınca uygulananlar**: `data_dir`, `bin_link`, `metrics_listen`, `web_listen`, `reported_version` ve bütün environment variable'lar. Bu gruptaki bir key değiştiğinde adı servis log'una yazılır.
- **Kayıt eklenirken okunan**: `label`. Sonraki `openrunner configure` komutu veya web arayüzünden eklenen sonraki kayıt yeni değeri kullanır.

Değişen dosyada hata varsa veya dosya silindiyse servis hatayı log'una yazar ve bütün eski ayarları korur.

### Kayıt Ekleme ve Silme

Çalışan servis `<data_dir>/registrations/` dizinini config dosyasıyla aynı anda denetler. Bu yüzden `openrunner configure` ve `openrunner remove` komutlarından sonra yeniden başlatma gerekmez:

- **Eklenen kayıt**: Servis, aynı adlı eski bir kayıttan kalanları temizler. Ardından yeni kayıt için job almaya başlar.
- **Değiştirilen kayıt** (`configure --replace`): Eski kayıt yeni job almaz. Yeni kayıt, eskisinin çalışan job'ı bitince başlar.
- **Silinen kayıt**: Kayıt yeni job almaz ve çalışan job'ı bitince kapanır. Diğer kayıtlar etkilenmez.
- **Hata veren kayıt**: Servis hatayı log'una yazar ve kaydı dakikada bir yeniden dener. Her denemede kaydın dosyalarını yeniden okur. Diğer kayıtlar etkilenmez.

Hiç kayıt kalmadığında servis açık kalır ve yeni kayıt bekler. Kayıt yokken başlatılan servis de aynı şekilde bekler. Bunun tek istisnası ephemeral kayıttır: Job'ını bitirdiği anda başka kayıt yoksa süreç kapanır.

## Örnek `config.toml`

```toml
data_dir = "/var/lib/openrunner"
bin_link = "/usr/local/bin/openrunner"
execution_mode = "auto"
default_image = "ubuntu:24.04"
label = "openrunner"
log_level = "info"
log_format = "text"
auto_update = false
max_concurrent_jobs = 4
min_free_disk = "10GB"
cache_max_size = "10GB"
fork_pull_requests_disabled = ["public-repo"]
metrics_listen = "127.0.0.1:9090"

[registrations.public-repo]
execution_mode = "container"
cpus = "2"
memory = "4GB"

[registrations.internal-mac]
execution_mode = "host"
```

## HTTP Proxy Desteği

OpenRunner tanımlı olduğunda standart proxy environment variable'larını okur:

- `https_proxy` veya `HTTPS_PROXY`
- `http_proxy` veya `HTTP_PROXY`
- `no_proxy` veya `NO_PROXY`

İkisi birlikte ayarlandığında küçük harfli değişkenler önceliklidir. Loopback adresleri her zaman proxy'yi atlar ve URL içindeki proxy kimlik bilgileri loglarda maskelenir. `ALL_PROXY` / `all_proxy` bilinçli olarak okunmaz.

## HTTP Retry ve Timeout Ayarları

OpenRunner runner, broker ve results isteklerinde resmi HTTP ayar değişkenlerini destekler:

| Environment Variable                 | Aralık         | Varsayılan | Amaç                                          |
|--------------------------------------|----------------|------------|-----------------------------------------------|
| `GITHUB_ACTIONS_RUNNER_HTTP_RETRY`   | `3` - `10`     | `3`        | Geçici HTTP hatalarında yeniden deneme sayısı |
| `GITHUB_ACTIONS_RUNNER_HTTP_TIMEOUT` | `100` - `1200` | `100`      | Saniye cinsinden istek timeout süresi         |
