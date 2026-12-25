# Web Arayüzü ve MCP

Çalışan servis bir web arayüzü ve bir MCP server sunabilir. İkisi de varsayılan olarak kapalıdır ve ikisi de aynı işlemleri yapar:

- her kaydın durumunu gösterir
- çalışan ve biten işleri, adımların log'larını ve özetlerini gösterir
- çalışan bir işi iptal eder
- `config.toml` ayarlarını değiştirir
- kayıt ekler ve siler
- OpenRunner'ın yeni sürümünü yükler
- servisi yeniden başlatır

Web arayüzü tarayıcıda açılır. MCP server'ı Claude Code gibi bir yapay zekâ istemcisi kullanır. İkisi aynı adresi ve portu paylaşır, ancak giriş bilgileri ayrıdır. Birini açmadan diğerini kullanabilirsiniz.

!!! warning "Giriş yapan kişi runner'ı yönetir"
    Kullanıcı adı ve şifreyi veya MCP token'ını bilen kişi, işlerin nerede çalışacağını değiştirebilir ve başka repository'ler ekleyebilir. Bu bilgileri sunucunun yönetici şifresi gibi koruyun.

## Web Arayüzünü Açma

1. Şifrenizin hash'ini oluşturun. Komut şifreyi iki kez sorar ve tek bir satır yazar. Şifre en az 15 karakter olmalıdır.

    === "Linux (`systemd`)"

        ```sh
        sudo -u openrunner openrunner web-password
        ```

    === "macOS (`LaunchAgent`)"

        ```sh
        OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml" "$HOME/.local/bin/openrunner" web-password
        ```

    === "Windows"

        ```powershell
        openrunner web-password
        ```

2. `config.toml` dosyasına şu satırları ekleyin. Son satır, 1. adımdaki komutun yazdığı satırdır. Satırları ilk `[registrations.<ad>]` bölümünün üstüne koyun, çünkü TOML bir bölüm başlığının altındaki her satırı o bölüme ait sayar.

    ```toml
    web_listen = "127.0.0.1:8090"
    web_admin_user = "admin"
    web_admin_password_hash = "pbkdf2-sha256:600000:<salt>:<hash>"
    ```

3. `web_listen` yalnızca açılışta okunur. Bu yüzden çalışan iş yokken servisi bir kez yeniden başlatın:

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

Ardından web arayüzünün adresi servis log'unda görünür. `web_listen` tanımlıysa, ancak ne giriş bilgisi ne de MCP token'ı varsa servis başlamaz.

Tek kullanıcı vardır. Kullanıcı adını veya şifreyi değiştirmek için `config.toml` dosyasını düzenleyin. Servis değişikliği yeniden başlatmadan uygular ve bütün oturumları kapatır. Web arayüzü ve MCP server bu değerleri göstermez ve değiştiremez.

## Web Arayüzüne Girme

`web_listen` yalnızca `127.0.0.1` veya `[::1]` gibi bir loopback adresi kabul eder. Bu yüzden başka makineler porta ulaşamaz. Sayfayı başka bir makineden açmanın iki yolu vardır.

### SSH Tüneli ile

```sh
ssh -L 8090:127.0.0.1:8090 <kullanıcı>@<sunucu>
```

Tüneli açık tutun ve `http://127.0.0.1:8090` adresine gidin. İki tarafta da aynı port numarasını kullanın, çünkü servis başka bir port için gelen istekleri reddeder.

Safari, HTTPS olmayan adreslerde oturumu saklamaz. Tünel için Chrome veya Firefox ya da HTTPS sunan bir reverse proxy kullanın.

### HTTPS Sunan Bir Reverse Proxy ile

Aynı makineye bir reverse proxy kurun ve adresini `config.toml` dosyasına yazın:

```toml
web_url = "https://runner.example.com"
```

`web_url`, yol içermeyen bir `https://` adresidir. Servis yalnızca `Host` header'ı `web_url` adresinin host'u veya kendi loopback adresi olan isteklere cevap verir. Varsayılan olarak Caddy birincisini, nginx ikincisini gönderir. Bu yüzden ikisinde de `Host` için ayar gerekmez.

=== "Caddy"

    ```text
    runner.example.com {
        reverse_proxy 127.0.0.1:8090
    }
    ```

=== "nginx"

    ```nginx
    location / {
        proxy_pass http://127.0.0.1:8090;
    }
    ```

## Web Arayüzünü Kullanma

Arayüzün dili tarayıcınıza, teması sisteminize göre seçilir. İkisini de menüden değiştirebilirsiniz.

| Sayfa        | Yapabilecekleriniz                                                                                                                                   |
|--------------|------------------------------------------------------------------------------------------------------------------------------------------------------|
| **Durum**    | Sürümü, her kaydın GitHub bağlantısını ve son işleri görürsünüz                                                                                      |
| **İşler**    | Bir işin adımlarını, log'larını ve özetlerini açar, çalışan adımı canlı izler veya işi iptal edersiniz                                               |
| **Kayıtlar** | Repository, organization veya enterprise ekler ya da silersiniz; sunucuyu bir [GitHub App](github-app.tr.md)'e bağlarsınız                           |
| **Ayarlar**  | `config.toml` ayarlarını değiştirirsiniz. Sayfa her ayarın ne zaman uygulandığını yazar ve bir environment variable'ın belirlediği ayarları kilitler |
| **Sistem**   | Yeni sürümü yükler veya servisi yeniden başlatırsınız                                                                                                |

- **Oturum**: Oturum, son kullanımdan 7 gün sonra kapanır. Servis yeniden başlayınca da kapanır.
- **Başlıyor**: Servis açıldıktan sonra temizlik yaparken kayıtlar "başlıyor" durumunda görünür. Temizlik bitene kadar iş alınmaz. Ayrıntılar: [Açılışta Crash Cleanup](observability-and-maintenance.tr.md#aclsta-crash-cleanup).
- **Bekliyor**: [Yeni iş sınırlarından](configuration.tr.md#sunucudaki-job-saysn-snrlama) biri dolunca **Durum** sayfası nedenini yazar ve boştaki her kaydı "Bekliyor" olarak gösterir. GitHub bu kaydı Offline gösterebilir.
- **İşler**: Sayfa, web arayüzü veya MCP server açıkken bu servisin çalıştırdığı işleri gösterir. Ayrıntılar: [İş Geçmişi](observability-and-maintenance.tr.md#is-gecmisi).
- **Kayıtlar**: Her işlemde bir registration token, removal token veya personal access token (PAT) girersiniz. Servis token'ı yalnızca o işlemde kullanır ve kaydetmez. Buradan silinen kaydın `config.toml` içindeki kendi ayarları da silinir. `openrunner remove` bu ayarları dosyada bırakır.
- **Ayarlar**: Kaydedilen değişiklik dosyadaki yorumları korur. Servis bir değişiklikle başlayamayacaksa değişiklik reddedilir ve dosya olduğu gibi kalır.
- **Yeniden başlatma ve güncelleme**: Servis yeni iş almaz, çalışan işlerin bitmesini bekler ve ardından yeniden başlar. Ayrıntılar: [Web Arayüzünden Güncelleme](updating-and-troubleshooting.tr.md#web-arayuzunden-guncelleme).

### Ayarlar Sayfası Değiştirmeye İzin Vermiyorsa

Servisin `config.toml` dosyasının dizinine yazabilmesi gerekir. Linux'ta web arayüzünden önceki kurulumlar bu izni vermez. Yeni `deploy/install.sh` betiğini bir kez çalıştırın. Ardından çalışan iş yokken servisi `sudo systemctl restart openrunner` ile yeniden başlatın. `openrunner update`, `systemd` unit'ini değiştirmez.

## MCP Server'ı Açma

1. Bir token oluşturun. Komut token'ı bir kez gösterir ve `config.toml` için token'ın hash'ini içeren satırı yazar:

    === "Linux (`systemd`)"

        ```sh
        sudo -u openrunner openrunner mcp-token
        ```

    === "macOS (`LaunchAgent`)"

        ```sh
        OPENRUNNER_CONFIG="$HOME/.config/openrunner/config.toml" "$HOME/.local/bin/openrunner" mcp-token
        ```

    === "Windows"

        ```powershell
        openrunner mcp-token
        ```

2. Satırı `config.toml` dosyasına, ilk `[registrations.<ad>]` bölümünün üstüne ekleyin:

    ```toml
    web_listen = "127.0.0.1:8090"
    mcp_token_hash = "sha256:<hash>"
    ```

3. `web_listen` satırını yeni eklediyseniz servisi bir kez yeniden başlatın. `web_listen` ile çalışan bir servis token'ı yeniden başlatmadan alır.

MCP server'ın adresi `<web arayüzünün adresi>/mcp` biçimindedir. Örneğin `http://127.0.0.1:8090/mcp` veya `https://runner.example.com/mcp`. [SSH tüneli ve reverse proxy](#web-arayuzune-girme) bu adreste de aynı şekilde çalışır.

Token'ı kaybederseniz yenisini oluşturun ve satırı değiştirin. Servis dosyayı okuduğu anda eski token geçersiz olur.

### İstemciyi Bağlama

Server, Streamable HTTP ile `2026-07-28` protokol sürümünü kullanır. Yalnızca daha eski sürümleri bilen istemci, bu sürümü bildiren bir hata alır. İstemci token'ı `Authorization` header'ında gönderir.

Claude Code:

```sh
claude mcp add --transport http openrunner http://127.0.0.1:8090/mcp --header "Authorization: Bearer <token>"
```

JSON ile ayarlanan istemciler genellikle şu biçimi kullanır:

```json
{
  "mcpServers": {
    "openrunner": {
      "type": "http",
      "url": "http://127.0.0.1:8090/mcp",
      "headers": { "Authorization": "Bearer <token>" }
    }
  }
}
```

### Tool'lar

| Tool                  | Değişiklik yapar mı? | Ne yapar?                                                                                   |
|-----------------------|----------------------|---------------------------------------------------------------------------------------------|
| `get_status`          | Hayır                | Sürümü, varsa yeni sürümü, kayıtları ve yeni iş alınmıyorsa nedenini gösterir               |
| `list_jobs`           | Hayır                | Geçmişteki işleri listeler, bir sayfada 25 iş vardır                                        |
| `get_job`             | Hayır                | Bir işi, adımlarını ve hatalarını gösterir                                                  |
| `get_step_log`        | Hayır                | Bir adımın log'unu en çok 32 KiB'lık parçalarla okur                                        |
| `get_step_summary`    | Hayır                | Bir adımın özetini en çok 32 KiB'lık parçalarla okur                                        |
| `cancel_job`          | Evet                 | Çalışan bir işi iptal eder                                                                  |
| `get_settings`        | Hayır                | Ayarları ve her değişikliğin ne zaman uygulandığını gösterir                                |
| `change_settings`     | Evet                 | `config.toml` ayarlarını değiştirir                                                         |
| `add_registration`    | Evet                 | Repository, organization veya enterprise ekler                                              |
| `connect_github_app`  | Evet                 | Servisi kendisine ait bir [GitHub App](github-app.tr.md)'e bağlayan sayfanın adresini verir |
| `remove_registration` | Evet                 | Kaydı ve `config.toml` içindeki kendi ayarlarını siler                                      |
| `install_update`      | Evet                 | `get_status` tool'unun gösterdiği yeni sürümü yükler                                        |
| `get_operation`       | Hayır                | Son kayıt ekleme, kayıt silme veya sürüm yükleme işleminin sonucunu gösterir                |
| `restart_service`     | Evet                 | Çalışan işler bitince servisi yeniden başlatır                                              |

### Yapay Zekâ İstemcisine Erişim Vermeden Önce

- **GitHub token'ı yapay zekâ sağlayıcısına gider.** Kayıt eklemek veya silmek için GitHub token'ını istemciye verirsiniz. Token, yapay zekâ modelinin sağlayıcısına gönderilir ve konuşma geçmişinde kalır. Registration token veya removal token kullanın, çünkü bu token'lar yalnızca bir saat geçerlidir. PAT ise süresi dolana veya siz iptal edene kadar geçerli kalır. PAT kullanacaksanız kaydı web arayüzünden ekleyin.
- **Yapay zekâ, işlerin yazdığı metinleri okur.** İş adları, log'lar ve özetler workflow'lardan gelir. Bir pull request bu metinlere yapay zekâ için talimat yazabilir. İstemciyi, değişiklik yapan bir tool'u kullanmadan önce size soracak şekilde ayarlayın.
