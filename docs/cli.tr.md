# CLI Referansı

OpenRunner on üç alt komut sunar: `configure`, `remove`, `run`, `update`, `reload`, `list`, `status`, `doctor`, `settings`, `set`, `web-password`, `mcp-token` ve `app connect`. Seçenek adları büyük/küçük harf duyarsız eşleştirilir. Aynı argüman birden fazla kez verilirse ilk değer geçerli olur.

## Genel Seçenekler

| Flag           | Açıklama                                   |
|----------------|--------------------------------------------|
| `--help`, `/?` | Komut kullanım bilgisini yazdırır ve çıkar |
| `--version`    | OpenRunner binary sürümünü yazdırır        |

## `openrunner configure`

Bir repository, organization veya enterprise hedefini `<data_dir>/registrations/<ad>` dizinine `0600` dosya izniyle kaydeder.

```sh
openrunner configure --unattended --url https://github.com/<org>/<repo> --token <token> --registration <ad>
```

### `configure` Seçenekleri

| Seçenek                | Tür    | Açıklama                                                                                                                  |
|------------------------|--------|---------------------------------------------------------------------------------------------------------------------------|
| `--unattended`         | Flag   | Etkileşimli soruları kapatır; verilmeyen alanlar için varsayılanları kullanır                                             |
| `--url <url>`          | String | Hedef repository, organization veya enterprise URL'si (`--unattended` ile zorunlu)                                        |
| `--token <token>`      | String | GitHub registration token (`--pat` verilmediyse `--unattended` ile zorunlu)                                               |
| `--pat <token>`        | String | Registration token almak için `--token` yerine kullanılan personal access token                                           |
| `--name <ad>`          | String | GitHub arayüzünde görünen runner adı (varsayılan: hostname)                                                               |
| `--runnergroup <grup>` | String | Runner grubu adı (varsayılan: Default)                                                                                    |
| `--labels <L1,L2,...>` | String | Virgülle ayrılmış özel label listesi (`--no-default-labels` kullanılırsa zorunlu)                                         |
| `--no-default-labels`  | Flag   | Varsayılan label'ları (`self-hosted`, `<os>`, `<arch>` ve `openrunner`) eklemez                                           |
| `--work <dizin>`       | String | Kayda yazılan çalışma dizini adı (varsayılan `_work`); job'ların çalıştığı dizini (`<data_dir>/work/<kayıt>`) değiştirmez |
| `--replace`            | Flag   | Aynı ada sahip mevcut runner kaydını değiştirir                                                                           |
| `--disableupdate`      | Flag   | Kayıtta otomatik runner güncellemesini devre dışı olarak işaretler                                                        |
| `--ephemeral`          | Flag   | Runner'ı tek job çalıştırıp ardından kendini kaldıracak biçimde yapılandırır                                              |
| `--registration <ad>`  | String | `<data_dir>/registrations/` altındaki kayıt dizini adı (varsayılan: runner adı); `.` ile başlayamaz                       |

### Script Uyumluluğu Seçenekleri

Resmi runner için yazılmış otomasyon script'lerinin hata vermemesi için `configure` komutu aşağıdaki seçenekleri sessizce kabul eder; OpenRunner servis kurulumunu değiştirmez:

- `--auth`
- `--generateServiceConfig`
- `--monitorsocketaddress`
- `--runasservice`
- `--username`
- `--windowslogonaccount`
- `--windowslogonpassword`

## `openrunner remove`

Runner kaydını GitHub'dan kaldırır (`--local` verilmediyse) ve yerel kayıt dosyalarını siler.

```sh
openrunner remove --token <token> --registration <ad>
```

### `remove` Seçenekleri

| Seçenek               | Tür    | Açıklama                                                         |
|-----------------------|--------|------------------------------------------------------------------|
| `--token <token>`     | String | GitHub removal token                                             |
| `--pat <token>`       | String | Removal token almak için personal access token                   |
| `--local`             | Flag   | GitHub API çağrısı yapmadan yalnız yerel kayıt dosyalarını siler |
| `--registration <ad>` | String | Kayıt dizini adı (yalnız tek kayıt varsa isteğe bağlıdır)        |

## `openrunner run`

Runner döngüsünü başlatır. `--jitconfig` verilmediğinde OpenRunner `<data_dir>/registrations/` altındaki tüm kayıtları yükler ve aynı süreç içinde eşzamanlı çalıştırır. Sonradan `configure` ile eklenen kaydı da çalıştırır, silinen kaydı bırakır. Hiç kayıt yoksa süreç açık kalır ve kayıt bekler. Ayrıntılar: [Kayıt Ekleme ve Silme](configuration.tr.md#kayt-ekleme-ve-silme).

```sh
openrunner run
```

### `run` Seçenekleri

| Seçenek                 | Tür    | Açıklama                                                                              |
|-------------------------|--------|---------------------------------------------------------------------------------------|
| `--jitconfig <base64>`  | String | Kodlanmış Just-In-Time (JIT) yapılandırma payload'ı ile tek bir geçici job çalıştırır |
| `--startuptype <değer>` | String | Resmi servis script'leriyle uyumluluk için kabul edilir                               |

!!! note "`--once` flag'i bilinçli olarak reddedilir"
    OpenRunner `--once` seçeneğini desteklemez. Tek job çalıştırıp çıkan runner'lar için `configure --ephemeral` veya `run --jitconfig` kullanın.

!!! note "Windows'ta `openrunner service`"
    `install.ps1` ile kurulan Windows servisi OpenRunner'ı bu komutla başlatır. Komut yalnızca Windows onu servis olarak başlattığında çalışır. Terminalde `openrunner run` kullanın.

## `openrunner update`

İmzalı bir OpenRunner sürümünü denetler veya `<data_dir>/versions/<sürüm>/openrunner` konumuna kurup `bin_link` symlink'ini atomik değiştirir. `bin_link`, `<data_dir>/versions/openrunner` symlink'ini gösteriyorsa bu symlink değiştirilir. Çalışan servis bundan sonra yeni job almaz, çalışan job'ların bitmesini bekler ve kendini yeni sürümde yeniden başlatır. Ayrıntılar: [Güncellemeden Sonra Servisi Yeniden Başlatma](updating-and-troubleshooting.tr.md#guncellemeden-sonra-servisi-yeniden-baslatma).

```sh
openrunner update --check
openrunner update
openrunner update --version <sürüm>
```

### `update` Seçenekleri

| Seçenek             | Tür    | Açıklama                                                                                           |
|---------------------|--------|----------------------------------------------------------------------------------------------------|
| `--check`           | Flag   | Dosyaları değiştirmeden release metadata'sını sorgular ve daha yeni sürüm olup olmadığını bildirir |
| `--version <sürüm>` | String | Belirli bir sürümü indirip kurar                                                                   |
| `--bin-link <yol>`  | Path   | Bu güncelleme komutu için config dosyasındaki `bin_link` yolunu ezer                               |
| `--force`           | Flag   | Hedef sürüm mevcut sürümle aynı veya daha eski olsa bile kurulumu zorlar                           |

## `openrunner reload`

Çalışan servisin config dosyasını ve kayıtlarını hemen yeniden okumasını sağlar ve sonucu yazdırır. Komutun seçeneği yoktur.

```sh
sudo -u openrunner openrunner reload
```

Yeniden yükleme başarılıysa çıkış kodu `0` olur. Config dosyasında hata varsa, kayıtlar listelenemezse veya hiçbir servis yanıt vermezse çıkış kodu `1` olur. Komut, silinen veya değiştirilen bir kaydın çalışan job'ının bitmesini beklemez. Komut servise `<data_dir>/control.sock` socket'i üzerinden ulaşır. Bu socket'i yalnızca servis kullanıcısı ve `root` açabilir.

Bu komuta yalnızca beklemek istemediğinizde ihtiyacınız olur. Servis, değişen config dosyasını ve kayıtları kendisi de fark eder. Ayrıntılar: [Değişiklikleri Çalışan Servise Uygulama](configuration.tr.md#degisiklikleri-calsan-servise-uygulama).

## `openrunner list`

`<data_dir>/registrations/` altındaki kayıtları listeler. Her kaydın adını, GitHub adresini ve çalışma modunu (`auto`, `host` veya `container`) gösterir. Komutun seçeneği yoktur. Servis kapalıyken de çalışır ve kimlik bilgisi dosyalarını açmaz.

```sh
sudo -u openrunner openrunner list
```

Okunamayan kayıt da listede kalır ve satırında nedeni yazar. Bu durumda çıkış kodu `1`, diğer durumlarda `0` olur.

## `openrunner status`

Çalışan servisin ne yaptığını gösterir. Sürüm, başlangıç zamanı, her kaydın bağlı olup olmadığı ve job çalıştırıp çalıştırmadığı yazılır. Komutun seçeneği yoktur. Web arayüzü kapalıyken de çalışır.

```sh
sudo -u openrunner openrunner status
```

[Yeni job sınırlarından](configuration.tr.md#sunucudaki-job-saysn-snrlama) biri dolunca nedeni yazılır ve boştaki her kayıt `waiting` olarak görünür. Servis yeniden başlamak için çalışan job'ların bitmesini bekliyorsa bu da yazılır. Yeni sürüm bilgisi yalnızca [web arayüzü, MCP server](web-interface.tr.md) veya [`auto_update`](updating-and-troubleshooting.tr.md#otomatik-guncelleme) açıkken görünür, çünkü servis yeni sürümü yalnızca o zaman denetler.

Servis yanıt verirse çıkış kodu `0`, hiçbir servis yanıt vermezse `1` olur. Bu yüzden komutu izleme script'lerinde kullanabilirsiniz. Komut `reload` gibi `<data_dir>/control.sock` socket'ini kullanır. Bu socket'i yalnızca servis kullanıcısı ve `root` açabilir.

## `openrunner doctor`

Bu makinede job çalışmasını engelleyen sorunları arar. Komutun seçeneği yoktur ve hiçbir şeyi değiştirmez. Denetimlerin sonucu kullanıcının izinlerine bağlıdır, bu yüzden komutu servis kullanıcısıyla çalıştırın:

```sh
sudo -u openrunner openrunner doctor
```

Her denetim bir satır yazar. Satır `ok`, `warning`, `error` veya `skipped` ile başlar ve nedeni gösterir. En az bir satır `error` ise çıkış kodu `1`, diğer durumlarda `0` olur.

| Denetim          | Neye bakar                                                                                                                                                                                                             |
|------------------|------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `config file`    | Ayarlar geçerlidir ve servis bu ayarlarla başlayabilir. Ayarlar okunamazsa diğer denetimler atlanır.                                                                                                                   |
| `data directory` | Kullanıcı `data_dir` dizinini listeleyebilir ve içinde dosya oluşturabilir.                                                                                                                                            |
| `service`        | Çalışan bir servis yanıt verir. Servis kapalıysa sonuç `warning` olur.                                                                                                                                                 |
| `docker`         | Docker engine yanıt verir ve sürümü yeterlidir. Sorun varsa sonuç, `container` modunu kullanan bir kayıt olduğunda `error`, `auto` modunda `warning` olur. `host` modunda, macOS'ta ve Windows'ta bu denetim atlanır.  |
| `selinux`        | `bin_link` ile gösterilen binary'nin tipi `bin_t` olur. SELinux enforcing değilse bu denetim atlanır.                                                                                                                  |
| `connection`     | GitHub, job'ların kullandığı her adreste yanıt verir. Yanıt GitHub'dan değil, örneğin bir proxy'den gelirse sonuç `error` olur.                                                                                        |
| `registration`   | GitHub her kaydın kimlik bilgilerini kabul eder. Komut bir access token ister, bu token'ı göstermez ve saklamaz. GitHub'da silinmiş kayıt `error`, yarıda kalan bir `configure` komutundan kalan dizin `warning` olur. |

İstekler, komutu çalıştırdığınız ortamın proxy değişkenlerini ve sertifikalarını kullanır. Proxy yalnızca servis için tanımlıysa aynı değişkenleri komut için de tanımlayın.

## `openrunner settings`

Config dosyasındaki ayarları listeler. Her ayarın adı, değeri ve değişikliğinin ne zaman uygulandığı yazılır. Ayarı bir environment variable belirliyorsa bunun yerine değişkenin adı görünür. Listenin sonunda tek tek kayıtlara ait değerler yer alır. Komutun seçeneği yoktur ve servis kapalıyken de çalışır.

```sh
sudo -u openrunner openrunner settings
```

Listede, [web arayüzünün](web-interface.tr.md) **Ayarlar** sayfasında değiştirebildiğiniz ayarlar bulunur. Web arayüzünün giriş bilgileri ve MCP token'ının hash'i gösterilmez.

## `openrunner set`

Config dosyasındaki bir ayarı değiştirir. Çalışan servis değişikliği hemen uygular. Yeniden başlatma isteyen ayarlar, servis yeniden başlayınca uygulanır. Ayarın adı, `openrunner settings` komutunun listelediği adlardan biridir.

```sh
sudo -u openrunner openrunner set max_concurrent_jobs 2
sudo -u openrunner openrunner set min_free_disk 10GB
sudo -u openrunner openrunner set fork_pull_requests_disabled repo-a,repo-b
sudo -u openrunner openrunner set execution_mode container --registration repo-a
```

| Seçenek               | Tür   | Açıklama                                                                                                                                              |
|-----------------------|-------|-------------------------------------------------------------------------------------------------------------------------------------------------------|
| `--registration <ad>` | Metin | `cpus`, `memory`, `execution_mode`, `cache_server` veya `extra_env` ayarını yalnızca bu kayıt için değiştirir; `""` değeri kaydın kendi ayarını siler |

`extra_env`, [kaydın bütün environment variable'larını](configuration.tr.md#bir-kaydn-joblarna-environment-variable-verme) birlikte alır. Her satıra bir `AD=değer` yazılır. Yeni değerde adı geçmeyen environment variable silinir:

```sh
sudo -u openrunner openrunner set extra_env $'LANG=C.UTF-8\nJAVA_HOME=/opt/jdk' --registration repo-a
```

Komut dosyadaki yorumları ve diğer satırları korur. Hatalı değeri, bir environment variable'ın belirlediği ayarı ve servisin başlayamayacağı bir değişikliği reddeder. Bu durumda dosya olduğu gibi kalır ve çıkış kodu `1` olur. Çalışan servis değişikliği almadıysa çıkış kodu yine `1` olur.

## `openrunner web-password`

Web arayüzünün şifresini iki kez sorar ve `config.toml` için `web_admin_password_hash` satırını yazdırır. Şifre en az 15 karakter olmalıdır. Komutun seçeneği yoktur ve hiçbir dosyayı değiştirmez.

```sh
sudo -u openrunner openrunner web-password
```

Sorular standard error'a, satır standard output'a yazılır. Ayrıntılar: [Web Arayüzünü Açma](web-interface.tr.md#web-arayuzunu-acma).

## `openrunner mcp-token`

MCP istemcileri için rastgele bir token oluşturur ve `config.toml` için `mcp_token_hash` satırını yazdırır. Komutun seçeneği yoktur ve hiçbir dosyayı değiştirmez.

```sh
sudo -u openrunner openrunner mcp-token
```

Token standard error'a, satır standard output'a yazılır. Token yalnızca bu bir kez gösterilir ve config dosyasında yalnızca hash'i durur. Ayrıntılar: [MCP Server'ı Açma](web-interface.tr.md#mcp-server-acma).

## `openrunner app connect`

Bu sunucuyu, GitHub hesabınızda kendisine ait bir GitHub App'e bağlar. Komutun seçeneği yoktur.

```sh
sudo -u openrunner openrunner app connect
```

Komut bu sunucunun bir adresini (`http://127.0.0.1:<port>/...`) yazdırır ve bekler. Adresi sunucudaki bir tarayıcıda açın. Başka bir bilgisayardan bağlanıyorsanız önce komutun yazdırdığı SSH tünelini açın (`ssh -L <port>:127.0.0.1:<port> SERVER`, `SERVER` yerine sunucunun SSH adını yazın) ve açık tutun. Ardından aynı adresi o bilgisayarın tarayıcısında açın.

Sayfa sunucunun isteğini GitHub'a gönderir ve App'i orada onaylarsınız. GitHub tarayıcıyı sunucunun aynı adresine geri gönderir, bu yüzden App'in kodu başka hiçbir siteye ulaşmaz. Komut ardından App'i ve anahtarını GitHub'dan alır, `<data_dir>/github-app.json` dosyasında (`0600` izniyle) saklar, App'in repolarını seçeceğiniz adresi yazdırır ve biter.

Adres bir saat geçerlidir ve bir kez kullanılır. Bu bir saatin sonunda komut App almadan biter. Bir sunucu tek bir App tutar, bu yüzden komut App'i olan sunucuyu reddeder. Sunucu App alamadığında exit code `1` olur. GitHub, App'i komut onu almadan önce kaydeder: onayınızdan sonra komut başarısız olursa, yeniden başlamadan önce yeni App'i GitHub'da silin (Settings, Developer settings, GitHub Apps).

Web arayüzünün Kayıtlar sayfası App'i bu komut olmadan, tek düğmeyle bağlar. Sunucunun App ile ne yaptığı [GitHub App ile Kayıt](github-app.tr.md) kılavuzunda anlatılır.

## Environment Girişleri (`ACTIONS_RUNNER_INPUT_*`)

OpenRunner, `configure` ve `run` komutlarında `ACTIONS_RUNNER_INPUT_<AD>` environment variable'larını okur:

| Değişken                            | Karşılık Gelen CLI Seçeneği |
|-------------------------------------|-----------------------------|
| `ACTIONS_RUNNER_INPUT_URL`          | `--url`                     |
| `ACTIONS_RUNNER_INPUT_TOKEN`        | `--token`                   |
| `ACTIONS_RUNNER_INPUT_PAT`          | `--pat`                     |
| `ACTIONS_RUNNER_INPUT_NAME`         | `--name`                    |
| `ACTIONS_RUNNER_INPUT_RUNNERGROUP`  | `--runnergroup`             |
| `ACTIONS_RUNNER_INPUT_LABELS`       | `--labels`                  |
| `ACTIONS_RUNNER_INPUT_WORK`         | `--work`                    |
| `ACTIONS_RUNNER_INPUT_REPLACE`      | `--replace`                 |
| `ACTIONS_RUNNER_INPUT_EPHEMERAL`    | `--ephemeral`               |
| `ACTIONS_RUNNER_INPUT_JITCONFIG`    | `--jitconfig`               |
| `ACTIONS_RUNNER_INPUT_REGISTRATION` | `--registration`            |

## Çoklu Kayıt Kullanımı

Her repository, organization veya enterprise kaydına ayrı bir `--registration` adı verin:

```sh
sudo -u openrunner openrunner configure --unattended --url https://github.com/<org>/<repo-a> --token <token-a> --registration repo-a
sudo -u openrunner openrunner configure --unattended --url https://github.com/<org> --token <token-b> --registration org-b
```

Çalışan servis yeni kayıtları birkaç saniye içinde alır, yeniden başlatma gerekmez. macOS `LaunchAgent` kurulumlarında komutların başına `OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml"` ekleyin. Windows'ta bu kılavuzdaki bütün komutları yönetici olarak çalıştırın ve `sudo -u openrunner` bölümünü yazmayın. Her kayıt kendi kimlik bilgilerini `<data_dir>/registrations/<ad>` dizininde saklar ve iş alanlarını `<data_dir>/work/<ad>` altında izole eder.
