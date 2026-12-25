# Yapılandırma

OpenRunner ayarları bir TOML yapılandırma dosyasından ve environment variable'lardan okur.

## Dosya Yolu ve Öncelik Sırası

- **Linux (`systemd`) varsayılanı**: `/etc/openrunner/config.toml`
- **macOS (`LaunchAgent`) varsayılanı**: `$HOME/.config/openrunner/config.toml` (`OPENRUNNER_CONFIG` ile verilir)
- **Windows varsayılanı**: `C:\ProgramData\openrunner\config.toml`. `data_dir` varsayılanı `C:\ProgramData\openrunner`, `bin_link` varsayılanı `C:\ProgramData\openrunner\versions\current\openrunner.exe` olur. Yolları tek tırnak içinde yazın, çünkü TOML çift tırnak içindeki `\` karakterini kaçış karakteri sayar. Servisin ortam değişkenleri `HKLM\SYSTEM\CurrentControlSet\Services\openrunner` registry anahtarının `Environment` değerindedir.
- **Özel yol**: `OPENRUNNER_CONFIG=/yol/config.toml` ayarlayın

Config dosyası yoksa (ve `OPENRUNNER_CONFIG` özellikle bulunmayan bir dosyaya işaret edilmediyse) OpenRunner yerleşik varsayılanlarla çalışır. Bilinmeyen TOML key'leri yok sayılır; böylece daha yeni bir sürüme ait config dosyaları sorunsuz yüklenir.

Her TOML key'i `OPENRUNNER_<KEY>` biçimindeki büyük harfli environment variable ile geçersiz kılınabilir. Environment variable her zaman TOML dosyasına göre önceliklidir.

## Genel Ayarlar

| TOML Key                      | Environment Variable                     | Varsayılan                                                           | Geçerli Değerler ve Kısıtlamalar                                                                                                                                                                                 |
|-------------------------------|------------------------------------------|----------------------------------------------------------------------|------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `data_dir`                    | `OPENRUNNER_DATA_DIR`                    | `/var/lib/openrunner`                                                | `versions/`, `registrations/`, `work/`, `cache/` (`actions/` ve `tools/`), `externals/`, `history/` ve `pages/` dizinlerini tutan mutlak yol (`deploy/install-macos.sh` `$HOME/.local/share/openrunner` ayarlar) |
| `execution_mode`              | `OPENRUNNER_EXECUTION_MODE`              | `auto`                                                               | `auto`, `host` veya `container`                                                                                                                                                                                  |
| `default_image`               | `OPENRUNNER_DEFAULT_IMAGE`               | `ghcr.io/kilimcininkoroglu/openrunner-job:full`                      | `container:` içermeyen `container`-modu veya yalnız servis tanımlı job'ların image'ı ([Job Image'ları](job-images.tr.md) sayfasına bakın); boş, boşluklu, tırnaklı veya `-` ile başlayan değer reddedilir        |
| `label`                       | `OPENRUNNER_LABEL`                       | `openrunner`                                                         | Kayıtlara eklenen sistem label'ı; en fazla 256 UTF-16 birimi, virgül ve kenar boşluğu içeremez                                                                                                                   |
| `log_level`                   | `OPENRUNNER_LOG_LEVEL`                   | `info`                                                               | `error`, `warn`, `info`, `debug` veya `trace`                                                                                                                                                                    |
| `log_format`                  | `OPENRUNNER_LOG_FORMAT`                  | `text`                                                               | `text` veya [her satırı bir JSON nesnesi](observability-and-maintenance.tr.md#json-bicimi) olarak yazan `json`                                                                                                   |
| `cache_max_size`              | `OPENRUNNER_CACHE_MAX_SIZE`              | `10 GiB`                                                             | Negatif olmayan byte tam sayısı veya boyut metni (`B`, `KB`/`KIB`, `MB`/`MIB`, `GB`/`GIB`, `TB`/`TIB`)                                                                                                           |
| `cache_server`                | `OPENRUNNER_CACHE_SERVER`                | `false`                                                              | `true` veya `false`; `true` [`actions/cache` ve benzeri araçların cache'lerini bu sunucuda tutar](#dependency-cachelerini-sunucuda-tutma)                                                                        |
| `cache_server_max_size`       | `OPENRUNNER_CACHE_SERVER_MAX_SIZE`       | `20 GiB`                                                             | Bu cache'lerin bütün repository'ler için toplam boyut sınırı, `cache_max_size` ile aynı biçimde                                                                                                                  |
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
| `github_app_sync`             | `OPENRUNNER_GITHUB_APP_SYNC`             | `true`                                                               | `true` veya `false`; `false` iken servis, [GitHub App](github-app.tr.md)'inin repoları için kayıt eklemez ve kaldırmaz                                                                                           |
| `update_url`                  | `OPENRUNNER_UPDATE_URL`                  | `https://api.github.com/repos/KilimcininKorOglu/OpenRunner/releases` | Query veya fragment içermeyen temel `https://` URL'si                                                                                                                                                            |
| `bin_link`                    | `OPENRUNNER_BIN_LINK`                    | `/usr/local/bin/openrunner`                                          | `openrunner update` komutunun değiştirdiği kök olmayan mutlak symlink yolu (`deploy/install-macos.sh` `$HOME/.local/bin/openrunner` ayarlar)                                                                     |

## Kayıt Bazlı Geçersiz Kılmalar

`config.toml` içinde `[registrations.<ad>]` bölümleri kullanarak belirli kayıtlar için container CPU/bellek sınırları, `execution_mode` değeri, `cache_server` değeri veya environment variable'lar tanımlayabilirsiniz:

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
- `cache_server`: [Yerel cache sunucusu](#dependency-cachelerini-sunucuda-tutma) için `true` veya `false`.
- `extra_env`: Kaydın [job'larına verilen environment variable'lar](#bir-kaydn-joblarna-environment-variable-verme).

TOML yerine environment variable kullanırken:

- `OPENRUNNER_REGISTRATION_LIMITS="<kayıt>:cpus=<n>;memory=<boyut>,<kayıt2>:memory=<boyut>"`
- `OPENRUNNER_REGISTRATION_EXECUTION_MODES="<kayıt>=<auto|host|container>,<kayıt2>=host"`
- `OPENRUNNER_REGISTRATION_CACHE_SERVERS="<kayıt>=<true|false>,<kayıt2>=false"`
- `OPENRUNNER_REGISTRATION_EXTRA_ENV='{"<kayıt>":{"<AD>":"<değer>"}}'` (JSON biçimindedir, bu yüzden değerde dosya yolu veya listedeki her karakter kullanılabilir)

Bu environment variable'lar tanımlandığında TOML içindeki ilgili kayıt ayarlarının tamamını ezer (boş değer eşlemeyi temizler).

### Bir Kaydın Job'larına Environment Variable Verme

Job'lar servisin ortamındaki environment variable'ları alır. `extra_env` bunları tek bir kaydın job'ları için değiştirir. Resmi runner'da aynı işi runner'ın `.env` dosyası yapar:

```toml
[registrations.repo-a.extra_env]
LANG = "C.UTF-8"
JAVA_HOME = "/opt/jdk"
DEBUG = ""
ACTIONS_RUNNER_HOOK_JOB_STARTED = "/opt/hooks/repo-a.sh"
```

- Buradaki değer, servisin ortamındaki aynı adlı değerin yerine geçer. Boş değer, environment variable'ı job'lardan kaldırır.
- Değerler host üzerinde çalışan adımlara, action'lara ve [job hook'larına](security-and-hooks.tr.md#job-yasam-dongusu-hooklar) verilir. Container içindeki adımlar bunları almaz. O adımlar için workflow'daki `env:` alanını kullanın.
- Workflow'daki `env:` değeri, `extra_env` değerinden önce gelir.
- Değerleri yalnızca job'lar alır. Servisin kendi ayarları, örneğin proxy, yine servisin ortamından gelir.
- Her değer tek satırdır. `RUNNER_TRACKING_ID` değerini OpenRunner kendisi belirler, bu yüzden burada verilen değerin etkisi olmaz.

Bu değerler gizli değildir. Job log'larında maskelenmezler. Web arayüzünü açabilen veya MCP token'ını bilen herkes onları okuyabilir ve değiştirebilir. Token ve şifreleri GitHub secret'larında tutun.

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

## Dependency Cache'lerini Sunucuda Tutma

`actions/cache`, `setup-node`, `setup-go`, `type=gha` kullanan Docker build'leri ve benzeri araçlar cache'lerini normalde GitHub'da saklar. OpenRunner bu cache'leri sunucunun diskinde tutabilir. Workflow'larda değişiklik gerekmez. Yerel cache sunucusu varsayılan olarak kapalıdır:

```toml
cache_server = true
cache_server_max_size = "20GB"

[registrations.repo-a]
cache_server = false
```

- **`cache_server`**, yerel cache sunucusunu bütün kayıtların job'ları için açar. Kendi değeri olan kayıt o değeri kullanır. Örnekte `repo-a` job'larının cache'leri GitHub'da kalır.
- **`cache_server_max_size`**, bütün repository'lerin cache'leri için tek bir sınırdır. Yeni cache'e yer gerektiğinde önce en uzun süredir kullanılmayan cache'ler silinir. Sınırdan büyük olan cache kaydedilmez.

GitHub'daki ve sunucudaki cache'ler birbirinden ayrıdır:

- Yerel cache sunucusunu açtıktan veya kapattıktan sonra ilk job'lar cache bulamaz ve yenisini oluşturur.
- Her sunucunun kendi cache'leri vardır. Job'ları birden çok sunucuda veya GitHub'ın makinelerinde de çalışan repository'nin cache'leri her yerde ayrıdır.
- Repository'nin GitHub'daki cache listesi yerel cache'leri göstermez.

GitHub'ın erişim kuralları geçerli kalır. Job, kendi branch'inin ve varsayılan branch'in cache'lerini okur. Pull request, varsayılan branch'in cache'lerine yazamaz. Her repository yalnızca kendi cache'lerini görür.

Yerel cache sunucusuna başka makinelerden ulaşılamaz. Docker'ın bridge adresini (çoğu sunucuda `172.17.0.1`) dinler. Docker yoksa ve macOS'ta `127.0.0.1` adresini dinler. Port'u sistem seçer. Sunucudaki her process ve container port'a bağlanabilir, ancak yalnızca çalışan bir job'ın secret'ını taşıyan adres sunucuyu açar. Her job kendi secret'ını alır. Secret, job bitince geçersiz olur ve job log'unda maskelenir. Sunucudaki firewall, container'ların bridge adresine ulaşmasına izin vermelidir.

Şu durumlarda `cache_server` açık olsa da job GitHub'daki cache'leri kullanır:

- Sunucu başlatılamaz (örneğin Docker yanıt vermez) veya GitHub job'a cache izni vermemiştir. Servis log'unda `The job does not use the local cache server` ile başlayan bir uyarı görünür.
- Süreç `--jitconfig` ile çalışır.

macOS'ta doğrudan host üzerinde çalışan bir job'ın `type=gha` kullanan Docker build'i yerel cache sunucusuna ulaşamaz, çünkü build Docker'ın sanal makinesinde çalışır. Böyle build'leri olan kayıt için `cache_server = false` ayarlayın.

Cache'ler `<data_dir>/actions-cache/` dizinindedir. Yerel cache sunucusunu kapattığınızda dosyalar silinmez. Silmek için servisi durdurun ve bu dizini kaldırın.

## Değişiklikleri Çalışan Servise Uygulama

Çalışan servis config dosyasını 5 saniyede bir denetler. Değişen dosyayı, dosya bir saniye boyunca aynı kaldığında okur. Değişikliği hemen uygulamak için [`openrunner reload`](cli.tr.md#openrunner-reload) komutunu çalıştırın. [`openrunner set`](cli.tr.md#openrunner-set) bir ayarı tek adımda değiştirir ve uygular.

- **Yeniden başlatmadan uygulananlar**: `default_image`, `execution_mode`, `fork_pull_requests_disabled`, `max_concurrent_jobs`, `min_free_disk`, `cache_max_size`, `cache_server`, `cache_server_max_size`, `history_max_days`, `history_max_size`, `log_level`, `log_format`, `auto_update`, `github_app_sync`, `update_url`, `web_url`, `web_admin_user`, `web_admin_password_hash`, `mcp_token_hash` ve bütün `[registrations.<ad>]` bölümleri. Yeniden yüklemeden sonra başlayan job'lar yeni değerleri kullanır. Çalışan job başladığı değerlerle biter. Yalnızca ortak `cache_max_size` ve `cache_server_max_size` sınırları çalışan job'lar için de geçerli olur. Değişen `log_level` veya `log_format`, servis log'unun sonraki satırından itibaren geçerlidir. `auto_update` açılınca servis yeni sürüm olup olmadığına hemen bakar. Değişen `update_url`, sonraki sürüm denetiminde ve sonraki güncellemede kullanılır. Kullanıcı adı veya şifre değişince web arayüzünün bütün oturumları kapanır.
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
default_image = "ghcr.io/kilimcininkoroglu/openrunner-job:full"
label = "openrunner"
log_level = "info"
log_format = "text"
auto_update = false
max_concurrent_jobs = 4
min_free_disk = "10GB"
cache_max_size = "10GB"
cache_server = true
cache_server_max_size = "20GB"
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

İkisi birlikte ayarlandığında küçük harfli değişkenler önceliklidir. Loopback adresleri her zaman proxy'yi atlar ve URL içindeki proxy kimlik bilgileri loglarda maskelenir. [Yerel cache sunucusunu](#dependency-cachelerini-sunucuda-tutma) kullanan job'ın `no_proxy` değerine bu sunucunun adresi eklenir. `ALL_PROXY` / `all_proxy` bilinçli olarak okunmaz.

## HTTP Retry ve Timeout Ayarları

OpenRunner runner, broker ve results isteklerinde resmi HTTP ayar değişkenlerini destekler:

| Environment Variable                 | Aralık         | Varsayılan | Amaç                                          |
|--------------------------------------|----------------|------------|-----------------------------------------------|
| `GITHUB_ACTIONS_RUNNER_HTTP_RETRY`   | `3` - `10`     | `3`        | Geçici HTTP hatalarında yeniden deneme sayısı |
| `GITHUB_ACTIONS_RUNNER_HTTP_TIMEOUT` | `100` - `1200` | `100`      | Saniye cinsinden istek timeout süresi         |
