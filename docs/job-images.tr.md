# Job Image'ları

OpenRunner, container içinde çalışan job'lar için hazır image'lar yayınlar. Bu image'larda workflow'ların en çok kullandığı araçlar bulunur, bu yüzden job'lar onları her seferinde yeniden kurmaz. Bütün image'lar tek bir paketin tag'leridir ve `x64` ile `arm64` için hazırlanır:

```text
ghcr.io/kilimcininkoroglu/openrunner-job
```

## Tag'ler

| Tag      | Ne için                                     | Başlıca araçlar                                                                                                                                                    |
|----------|---------------------------------------------|--------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `full`   | Küçük bir image gerektirmeyen bütün job'lar | Derleyiciler, `cmake`, `ninja`, Node.js, `npm`, `yarn`, Python, Docker CLI, `gh`, `upx`, `rsync`, `shellcheck`, `sqlite3`, `psql`, `mysql`, `minisign`, `jq`, `yq` |
| `go`     | Go                                          | Go                                                                                                                                                                 |
| `rust`   | Rust                                        | `rustup`, kararlı Rust sürümü, `clippy`, `rustfmt`, `gcc`, `musl-gcc`                                                                                              |
| `node`   | Node.js                                     | Node.js LTS, `npm`, `yarn`, `pnpm`                                                                                                                                 |
| `python` | Python                                      | Python, `pip`, `pipx`, `uv`, `gcc`                                                                                                                                 |
| `php`    | PHP                                         | PHP, `composer` ve `bcmath`, `curl`, `gd`, `intl`, `mbstring`, `mysqli`, `pdo_mysql`, `pdo_pgsql`, `pdo_sqlite`, `pgsql`, `sqlite3`, `xml`, `zip` eklentileri      |
| `java`   | Java ve Kotlin                              | JDK LTS, `mvn`, `gradle`                                                                                                                                           |
| `dotnet` | .NET                                        | .NET SDK LTS                                                                                                                                                       |
| `swift`  | Linux için Swift programları                | Swift ve paket yöneticisi                                                                                                                                          |

`java` image'ında Android SDK yoktur. iOS ve macOS uygulamaları Xcode ister. Bu yüzden onları `swift` image'ında değil, bir Mac'te host job'ı olarak derleyin.

Bütün image'lar Ubuntu 24.04 tabanlıdır ve `root` olarak çalışır. Hepsinde `bash`, `git`, `curl`, `jq`, `make`, `sudo`, `ssh`, `gh`, `upx`, `rsync`, `tar`, `zstd`, `xz`, `zip` ve `unzip` bulunur. Başka paketleri `apt-get update` ve `apt-get install` ile kurun. Bir dilin başka bir sürümü için o dilin action'ını kullanın, örneğin `actions/setup-go`.

`full`, `default_image` ayarının varsayılan değeridir: container içinde çalışan ve image belirtmeyen job'lar onu kullanır. Bu image'ı, ihtiyaç duyan ilk job indirir. Servis açılışta [tool cache sahipliğini](execution-modes.tr.md#tool-cache-sahipligi) onarıyorsa image o sırada iner.

## Image Kullanma

Tek bir job için image'ı workflow içinde yazın:

```yaml
jobs:
  test:
    runs-on: [self-hosted, openrunner]
    container: ghcr.io/kilimcininkoroglu/openrunner-job:go
    steps:
      - uses: actions/checkout@v7
      - run: go test ./...
```

Container içinde çalışan ve image belirtmeyen bütün job'lar için `default_image` ayarını değiştirin:

```sh
openrunner set default_image ghcr.io/kilimcininkoroglu/openrunner-job:full
```

## Sabit Sürümler

Yukarıdaki tag'ler yeni sürümlere geçer. Image'lar, paketlerin güvenlik güncellemelerini almak için her hafta yeniden derlenir. Her job image'ın yeni sürümü olup olmadığına baktığı için sonraki job yeni sürümü kullanır. Image'ı daha önce indirmiş bir sunucu yalnızca güncellenen paketleri indirir. Bir aracın sürümü değişirse image yeniden iner, yalnızca aynı kalan kısımları inmez. Yeni sürüm yoksa job hiçbir şey indirmez. Denetimden geçmeyen bir derleme hiçbir tag'i değiştirmez.

Her derleme ayrıca hiç değişmeyen bir tag alır. Bu tag image adından, tarihten ve bir numaradan oluşur, örneğin `go-20270104-12`. Bir job'ın kendiliğinden değişmemesi gerekiyorsa bu tag'i kullanın. Tag'lerin listesi [paket sayfasındadır](https://github.com/KilimcininKorOglu/OpenRunner/pkgs/container/openrunner-job).
