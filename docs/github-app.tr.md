# GitHub App ile Kayıt

Sunucu, kayıtlarını kendisi ekleyebilir. Sunucuyu bir kez, GitHub hesabınızda kendisine ait bir GitHub App'e bağlarsınız. Ardından repoları GitHub'da seçersiniz ve sunucu her repo için bir kayıt ekler. Sunucuda token yazmazsınız.

Token ile eklediğiniz kayıtlar, App'in kayıtlarının yanında eskisi gibi çalışır.

## Nasıl Çalışır

1. **Bağlama**: Sunucu, GitHub'dan hesabınızda özel bir GitHub App oluşturmasını ister. Bunu tarayıcıda onaylarsınız. App yalnızca bu sunucuya aittir.
2. **Repoları seçme**: GitHub'da App'i hesabınıza kurarsınız ve bütün repoları veya bazılarını seçersiniz.
3. **Sunucu kayıtları ekler**: Servis, App'in hangi repoları görebildiğini 5 dakikada bir okur. Bu sunucuda kaydı olmayan her repo için bir kayıt ekler.
4. **Kullanma**: Böyle bir repoda `runs-on: [self-hosted, openrunner]` yazan job bu sunucuda çalışır.

İlk okuma, servis başladıktan 20 saniye sonra yapılır. Yeni seçtiğiniz bir reponun kaydı en geç 5 dakika içinde eklenir.

## Sunucuyu Bağlama

Sunucuyu bir kez bağlayın. Şu üç yoldan birini kullanın.

- **Web arayüzü**: **Kayıtlar** sayfasını açın ve **GitHub'a bağlan** düğmesini seçin. App oluşturulunca GitHub tarayıcıyı sayfaya geri gönderir.
- **Komut satırı**: Sunucuda [`openrunner app connect`](cli.tr.md#openrunner-app-connect) komutunu çalıştırın ve yazdırdığı adresi açın.
- **MCP**: `connect_github_app` tool'u bir adres verir. Adresi, servise yapay zekâ istemcisiyle aynı adresten ulaşan bir tarayıcıda açın.

Komutun ve tool'un verdiği adres bir saat geçerlidir ve bir kez kullanılır.

App bağlanınca sunucu, repoları seçeceğiniz adresi gösterir. Seçimi sonradan GitHub'da değiştirebilirsiniz: **Settings**, **Applications**, **Installed GitHub Apps**, ardından App'in yanındaki **Configure**.

## Sunucu Seçiminizle Ne Yapar

| GitHub'da yaptığınız                     | Sunucunun yaptığı                                                           |
|------------------------------------------|-----------------------------------------------------------------------------|
| Bir repoyu seçmek                        | `<sunucu>-<repo>` adıyla bir kayıt ekler                                    |
| Bu sunucuda kaydı olan bir repoyu seçmek | Hiçbir şey yapmaz; sizin eklediğiniz kayıt tek kayıt olarak kalır           |
| Bir repoyu seçimden çıkarmak             | O repo için eklediği kaydı kaldırır; orada çalışan job normal biçimde biter |
| App'i hesabınızdan kaldırmak             | Eklediği bütün kayıtları kaldırır                                           |

- **Sizin kayıtlarınız**: Sunucu, token ile eklediğiniz bir kaydı hiçbir zaman kaldırmaz ve değiştirmez.
- **Bir kaydın ayarları**: App'in eklediği kayıt, `config.toml` ayarlarını diğer kayıtlar gibi kullanır. Ona `[registrations.<ad>]` bölümünde kendi değerlerini verebilir ve onu `fork_pull_requests_disabled` listesine ekleyebilirsiniz. Sunucu kaydı kaldırdığında bu değerler yerinde kalır. Repoyu yeniden seçtiğinizde kayıt aynı değerlerle geri gelir.
- **GitHub'daki satır**: Bir repoyu seçimden çıkardığınızda App o repoya artık ulaşamaz. O reponun runner listesinde sunucunun satırı offline olarak kalır. Satırı oradan silebilir veya bırakabilirsiniz: repoyu yeniden seçtiğinizde sunucu aynı satırı devralır.
- **Kendi kaldırdığınız kayıt**: Reposu seçili kaldığı sürece sunucu onu sonraki okumada yeniden ekler. Önce repoyu GitHub'da seçimden çıkarın.
- **Repo başına bir bağlantı**: Her kayıt GitHub'a bir açık bağlantı tutar ve aynı anda bir job çalıştırır. "All repositories" seçeneğinde sunucu, hesabın her reposu için bir kayıt ekler.

## Kendiliğinden Kaydı Kapatma

`github_app_sync` ayarı varsayılan olarak açıktır. `github_app_sync = false` iken sunucu kendiliğinden kayıt eklemez ve kaldırmaz. App bağlı kalır ve var olan kayıtlar çalışmaya devam eder.

```sh
sudo -u openrunner openrunner set github_app_sync false
```

Değişiklik yeniden başlatma gerektirmez. Ayrıntılar: [Yapılandırma](configuration.tr.md#genel-ayarlar).

## Sunucunun Sakladıkları

| Dosya                                      | İçerik                                                |
|--------------------------------------------|-------------------------------------------------------|
| `<data_dir>/github-app.json`               | App'in kimliği ve özel anahtarı (`0600` izniyle)      |
| `<data_dir>/github-app-registrations.json` | Sunucunun App için eklediği kayıtlar (`0600` izniyle) |

Özel anahtar sunucuda durur. Sunucu bu anahtarla, seçtiğiniz repolara self-hosted runner ekleyebilir ve bunları kaldırabilir. Seçmediğiniz bir repoda hiçbir şey yapamaz. App'in bu repolarda "Administration: read and write" izni vardır, çünkü GitHub bir runner kaydetmek için bu izni ister. `<data_dir>` dizinini yalnızca servis hesabının okuyabileceği biçimde tutun.

Erişimi geri almak için App'i GitHub'da hesabınızdan kaldırın veya silin (**Settings**, **Developer settings**, **GitHub Apps**).

## Bir Sorun Olduğunda

- **Repolar okunamadı**: Servis log'una `The repositories of the GitHub App were not read` satırı nedeniyle birlikte yazılır. Her neden bir kez yazılır. **Kayıtlar** sayfası ve [`openrunner status`](cli.tr.md#openrunner-status) son okumayı gösterir. Başarısız bir okuma hiçbir kaydı değiştirmez.
- **Kayıt eklenmiyor**: Servis, sunucudaki kayıtlardan birini okuyamadığında App için kayıt eklemez. Kaldırılmış bir kaydın dizininde başka dosyalar kaldığında da eklemez. Servis log'unda o kaydın adı yazar. Kaydı onarın veya silin, sonraki okuma kaldığı yerden devam eder.
- **Ad GitHub'da kullanılıyor**: Reponun başka bir runner'ı `<sunucu>-<repo>` adını taşıyorsa sunucu kayıt eklemez ve nedeni servis log'una bir kez yazar. O runner'ı GitHub'da kaldırın veya kaydı başka bir adla kendiniz ekleyin.
- **Bir işlem sürüyor**: Servis App için kayıt eklerken veya kaldırırken web arayüzü ve MCP başka bir işlem başlatmaz. Birkaç saniye sonra yeniden deneyin.
