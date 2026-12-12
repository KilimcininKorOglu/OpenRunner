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

| Metrik | Tür | Label'lar | Açıklama |
| --- | --- | --- | --- |
| `openrunner_registrations_connected` | `gauge` | Yok | Bağlı olan kayıt sayısı |
| `openrunner_reconnects_total` | `counter` | Yok | Kayıtlar genelindeki toplam session veya poll yeniden bağlanma sayısı |
| `openrunner_jobs_running` | `gauge` | Yok | Şu anda çalışan job sayısı |
| `openrunner_jobs_total` | `counter` | `result` (`succeeded`, `failed`, `canceled`) | Sonuca göre ayrılmış tamamlanan job toplamı |
| `openrunner_job_duration_seconds` | `summary` | Yok (`_sum`, `_count`) | Tamamlanan job'ların saniye cinsinden çalışma süresi özeti |
| `openrunner_lock_renew_errors_total` | `counter` | Yok | Başarısız job lock yenileme denemesi toplamı |
| `openrunner_crash_cleanups_total` | `counter` | Yok | Açılış crash cleanup sırasında silinen eski artifakt toplamı |

### Örnek Prometheus Scrape Yapılandırması

```yaml
scrape_configs:
  - job_name: openrunner
    static_configs:
      - targets: ["127.0.0.1:9090"]
```

## Açılışta Crash Cleanup

OpenRunner daemon'u job çalışırken beklenmedik biçimde durursa, kayıt sorgulamaları başlamadan önce açılış cleanup'ı çalışır:

1. `<data_dir>/pages` altında kalmış log yükleme bloklarını temizler.
2. `<data_dir>/registrations/` altındaki her kaydı tarar:
   - Kaydın etkin `execution_mode` ayarı `auto` veya `container` ise eski container'ları ve Docker ağlarını kaldırır.
   - `<data_dir>/_work/<kayıt>` altındaki artık `_temp` klasörlerini ve çalışma dizinlerini temizler.
   - `execution_mode = "host"` olan kayıtlarda Docker sorgularını tamamen atlar; `auto` modunda ise Docker yokluğu uyarılarını bastırır.
3. Temizlenen toplam öğe sayısını `openrunner_crash_cleanups_total` metriğine ekler.

## Ortak Action ve Tool Cache

Aynı `data_dir` dizinini paylaşan tüm kayıtlar indirilen action'ları (`<data_dir>/_actions`) ve tool cache'leri ortak kullanır; böylece aynı host'taki çoklu kayıtlarda aynı dosyalar tekrar indirilmez.

- `cache_max_size` (`OPENRUNNER_CACHE_MAX_SIZE`, varsayılan `10 GiB`) ile sınırlandırılır.
- Tam sayı byte veya boyut metni (`KB`/`KIB`, `MB`/`MIB`, `GB`/`GIB`, `TB`/`TIB`) destekler.
- Kullanım `cache_max_size` sınırını aştığında OpenRunner bütçe içinde kalmak için en eski girdileri siler.

## Loglama ve Tanılama

Log ayrıntısını `log_level` (`error`, `warn`, `info`, `debug`, `trace`; varsayılan `info`) ile belirleyin.

=== "Linux (`systemd`)"

    ```sh
    sudo journalctl -u openrunner -f
    sudo journalctl -u openrunner -n 200 --no-pager
    ```

=== "macOS (`LaunchAgent`)"

    ```sh
    tail -f "$HOME/Library/Logs/openrunner/openrunner.out.log" "$HOME/Library/Logs/openrunner/openrunner.err.log"
    ```

### Runner Tanılama Yüklemeleri

Bir workflow veya repository değişkeninde `ACTIONS_RUNNER_DEBUG` (`true`) açıldığında OpenRunner worker hata ayıklama günlüklerini toplar ve `Complete runner` adımında `Uploading runner diagnostic logs` ile `Completed runner diagnostic log upload` çıktıları eşliğinde bir zip arşivi yükler.
