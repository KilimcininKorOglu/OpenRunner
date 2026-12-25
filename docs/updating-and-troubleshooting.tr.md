# Güncelleme ve Sorun Giderme

OpenRunner, gömülü public key ve atomik symlink değişimi kullanarak kendini imzalı GitHub Releases paketlerinden günceller.

## OpenRunner Güncelleme

### Güncelleme Komutları

```sh
openrunner update --check
openrunner update
openrunner update --version <sürüm>
```

Mevcut flag'ler:

- `--check`: Dosyaları değiştirmeden `update_url` adresini sorgular ve en yeni release etiketini bildirir.
- `--version <sürüm>`: En son sürüm yerine belirli bir release etiketini indirip kurar.
- `--bin-link <yol>`: Bu komut çağrısı için `config.toml` içindeki `bin_link` yolunu geçersiz kılar.
- `--force`: Mevcut sürümle aynı veya daha eski bir sürüme geçmeye izin verir.

macOS `LaunchAgent` kurulumlarında `update` komutunun kullanıcı `data_dir` ve `bin_link` yollarını okuması için `OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml"` ayarını verin.

`.deb` veya `.rpm` paketiyle ya da Homebrew ile yapılan kurulumda da aynı komutlar kullanılır. Komutlar binary'yi değiştirir, pakete dokunmaz. Bu yüzden paket yöneticisi kurulu paketin sürümünü göstermeye devam eder. Homebrew kurulumunda `brew upgrade openrunner` da yeni sürümü kurar.

Windows'ta komutları yönetici olarak açtığınız PowerShell'de çalıştırın. Güncelleme `<data_dir>\versions\<sürüm>\openrunner.exe` dosyasını kurar ve `<data_dir>\versions\current` dizin junction'ını ona yönlendirir. Yeni process'in ID'si farklıdır, çünkü onu Windows servisi başlatır. Servisin kendi küçük process'i yeni sürüme, servis bir sonraki kez yeniden başlatıldığında geçer. `--force`, çalışan bir sürümün dosyasını değiştiremez.

### İmza ve Binary Doğrulama Zinciri

`bin_link` değişmeden önce `openrunner update` şu adımların tamamını doğrular:

1. `update_url` ve tüm asset URL'lerinin `https://` kullandığını denetler ve en fazla 5 yönlendirme izler.
2. İndirme boyut sınırlarını uygular (`1 MiB` metadata JSON, `64 KiB` `SHA256SUMS`, `8 KiB` `.minisig`, `64 MiB` binary).
3. `SHA256SUMS.minisig` imzasını gömülü public key (`RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy`) ile doğrular.
4. Hedef dosyanın `SHA256SUMS` özetini ve `<asset>.minisig` imzasını doğrular.
5. Çalıştırılabilir dosya başlığını denetler (Linux'ta ELF, Apple Silicon macOS'ta 64-bit Mach-O, Windows'ta `MZ`).
6. `--force` verilmedikçe aynı veya daha eski sürüme düşürmeyi reddeder.
7. Binary'yi atomik olarak `<data_dir>/versions/<sürüm>/openrunner` (`0755`) yoluna yazar ve `bin_link` symlink'ini atomik değiştirir. Linux kurulum betiğinin kurduğu gibi `bin_link`, `<data_dir>/versions/openrunner` yolunu gösteriyorsa bu symlink değiştirilir ve `bin_link` olduğu gibi kalır.

### Web Arayüzünden Güncelleme

[Web arayüzü veya MCP server](web-interface.tr.md) açıkken servis, başladıktan bir dakika sonra ve ardından günde bir kez `update_url` adresine bakar. Yeni sürüm **Durum** ve **Sistem** sayfalarında görünür. **Sistem** sayfasındaki **Güncellemeyi yükle** düğmesi, `openrunner update` ile aynı denetimleri ve aynı kurulumu yapar. `auto_update` kapalıyken siz düğmeye basmadan veya bir MCP istemcisi `install_update` tool'unu kullanmadan hiçbir sürüm yüklenmez.

Servis normal bir kullanıcıyla çalışır. Bu yüzden bir sürümü ancak `<data_dir>/versions` dizinine ve değiştireceği symlink'in dizinine yazabiliyorsa yükleyebilir. macOS kurulum betiği kurulumu böyle yapar. Linux'ta `deploy/install.sh`, servisin değiştirebileceği bir symlink'i `<data_dir>/versions` dizinine koyar. Bu symlink'ten önceki kurulumlarda yeni betiği bir kez çalıştırın. O zamana kadar sayfa yeni sürümü gösterir, siz de onu `openrunner update` ile kurarsınız.

### Otomatik Güncelleme

Servis yeni sürümleri size sormadan yükleyebilir. Bu özellik varsayılan olarak kapalıdır. Açmak için `auto_update` ayarını `config.toml` dosyasında veya **Ayarlar** sayfasında değiştirin:

```toml
auto_update = true
```

Servis bundan sonra yeni sürüm olup olmadığına hemen, her başlangıçtan bir dakika sonra ve günde bir kez bakar. Web arayüzü kapalıyken de bunu yapar. Yeni sürümü bulur bulmaz `openrunner update` ile aynı denetimleri yaparak yükler. Ardından sonraki bölümde anlatıldığı gibi kendini yeniden başlatır.

- **Yükleme zamanı**: Yükleme için saat seçemezsiniz. Yüklemeden yeniden başlatmaya kadar boştaki kayıtlar yeni job almaz. Bu süre, en uzun süren job bitince sona erer.
- **Web arayüzü**: Yeniden başlatma bütün açık oturumları kapatır. Ardından yeniden giriş yaparsınız.
- **Hata**: Servis nedeni log'una yazar, kurulu sürümle çalışmaya devam eder ve sonraki denetimde yeniden dener.
- **Gerekenler**: Servis, [yukarıdaki bölümde](#web-arayuzunden-guncelleme) anlatıldığı gibi yeni sürümü yazabilmelidir. Ayrıca `bin_link` üzerinden başlatılmış olmalıdır. Kurulum betikleri ikisini de sağlar.
- **Eski sürüm**: `--force` ile eski bir sürüm kurmadan önce `auto_update` ayarını kapatın. Kapatmazsanız servis en yeni sürümü yeniden yükler.

### Güncellemeden Sonra Servisi Yeniden Başlatma

Güncellemeden sonra servisi elle yeniden başlatmanız gerekmez. Çalışan servis `bin_link` yolunu 5 saniyede bir denetler. `openrunner update`, web arayüzü, `auto_update` veya kurulum betiği bu yola başka bir binary kurduğunda servis şu adımları uygular:

1. Yeni job almaz. GitHub boştaki kayıtları çevrimdışı gösterir.
2. Çalışan job'ların bitmesini bekler. Süre sınırı yoktur. Bu sırada bir job'ı GitHub üzerinden iptal edebilirsiniz.
3. Aynı process ID ile yeni sürümde kendini yeniden başlatır. Bütün kayıtlar tekrar çevrimiçi olur.

Boştaki kayıtlar, en uzun süren job bitene kadar çevrimdışı kalır. Bekleme sırasında servisi durdurursanız servis çalışan job'ları durdurur ve kendini yeniden başlatmaz.

Otomatik yeniden başlatma yalnızca servis `bin_link` üzerinden başlatıldıysa çalışır. Kurulan `systemd` unit'i ve `LaunchAgent` servisi böyle başlatır. Bekleme başladığında servis log'unda `A new version is installed.` satırı görünür. Bu satır güncellemeden sonraki 10 saniye içinde görünmezse çalışan sürümde otomatik yeniden başlatma yoktur. Bu durumda çalışan job yokken servisi bir kez elle yeniden başlatın:

=== "Linux (`systemd`)"

    ```sh
    sudo systemctl restart openrunner
    ```

=== "macOS (`LaunchAgent`)"

    ```sh
    launchctl kickstart -k "gui/$(id -u)/com.openrunner.agent"
    ```

=== "Windows"

    ```powershell
    Restart-Service openrunner
    ```

## Sorun Giderme

Önce [`openrunner doctor`](cli.tr.md#openrunner-doctor) komutunu çalıştırın. Komut ayarları, Docker'ı, SELinux'u, GitHub bağlantısını ve her kaydı denetler, bulduğu her sorunun nedenini yazar:

```sh
sudo -u openrunner openrunner doctor
```

### `Container operations are disabled in host execution mode` veya `Container operations are only supported on Linux runners`

- **Neden**: `execution_mode = "host"` aktifken veya Windows'taki bir kayıtta job bir `container:`, `services:` ya da Docker action adımı kullanmıştır. Windows container'ları her modda reddeder.
- **Çözüm**: Docker kurulu Linux sistemlerde (global veya `[registrations.<ad>]` altında) `execution_mode = "auto"` ya da `"container"` ayarlayın; container işleri için workflow'da Linux runner label'ı (`[self-hosted, Linux, openrunner]`) hedefleyin.

### Docker soket izin hatası (`permission denied`)

- **Neden**: Linux'ta `openrunner` kullanıcısı `docker` grubunda değildir veya Docker `deploy/install.sh` çalıştırıldıktan sonra kurulmuştur.
- **Çözüm**: Kullanıcıyı gruba ekleyip servisi yeniden başlatın:
  ```sh
  sudo usermod -aG docker openrunner
  sudo systemctl restart openrunner
  ```

### SELinux `systemd` üzerinden binary çalıştırmayı engelliyor

- **Neden**: SELinux enforcing sistemlerde `<data_dir>/versions` dizini `bin_t` etiketine sahip değildir (örneğin `data_dir` özel bir dizine taşınmışsa).
- **Çözüm**: Kalıcı `bin_t` etiketi uygulayın:
  ```sh
  sudo semanage fcontext -a -t bin_t '/var/lib/openrunner/versions(/.*)?'
  sudo restorecon -RF /var/lib/openrunner/versions
  ```

### Windows'ta `running scripts is disabled on this system` hatası

- **Neden**: Windows 10 ve 11 varsayılan olarak PowerShell script'i çalıştırmaz. `install.ps1` servis için bu izni verir, ancak kurumunuzun politikası önce gelir. Bu izni olmayan bir servis `install.ps1` ile kurulmamıştır.
- **Çözüm**: `install.ps1` script'ini `-Apply` ile yeniden çalıştırın ve çalışan job yokken servisi yeniden başlatın. Script'leri bir politika yasaklıyorsa politikanın yöneticisine başvurun veya adımlarda `shell: cmd` ya da `shell: bash` kullanın.

### Kayıt sırasında aynı runner adı zaten var hatası

- **Neden**: GitHub üzerinde aynı hedef altında aynı isimle aktif bir runner kaydı bulunmaktadır.
- **Çözüm**: `openrunner configure` komutuna `--replace` verin veya benzersiz bir `--name <runner-adı>` ve `--registration <dizin-adı>` kullanın.

### `ALL_PROXY` ayarının okunmaması

- **Neden**: OpenRunner `https_proxy`/`HTTPS_PROXY`, `http_proxy`/`HTTP_PROXY` ve `no_proxy`/`NO_PROXY` değişkenlerini okur; `ALL_PROXY` değişkenini bilinçli olarak yok sayar.
- **Çözüm**: Servis ortamında `https_proxy` ve `http_proxy` (gerekirse `no_proxy`) tanımlayın.

### `LaunchAgent` manuel `config.toml` değişikliklerini görmüyor

- **Neden**: CLI komutları `OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml"` verilmeden çalıştırılmıştır; bu durumda CLI varsayılan `/etc/openrunner/config.toml` yolunu okur.
- **Çözüm**: macOS `LaunchAgent` kurulumlarında `configure`, `remove`, `update`, `reload`, `list`, `status`, `doctor`, `settings` ve `set` çalıştırırken her zaman `OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml"` belirtin. Homebrew'un kurduğu `openrunner` komutu bunu kendisi yapar.

### `Fork pull request jobs are disabled for this registration.`

- **Neden**: Kayıt adı `fork_pull_requests_disabled` (`OPENRUNNER_FORK_PULL_REQUESTS_DISABLED`) listesindedir ve tetiklenen pull request bir fork üzerinden gelmektedir.
- **Çözüm**: Bu koruma yapılandırıldığı gibi çalışmaktadır. Yalnızca o kayıtta dış fork workflow'larına güveniyorsanız kayıt adını listeden çıkarın.
