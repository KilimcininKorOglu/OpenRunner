# Runner protokolü

[English](protocol.md)

Bu doküman, bir self-hosted runner ile github.com arasındaki HTTP protokolünü runner'ın kullandığı sırayla anlatır. OpenRunner bu protokolün runner tarafını uygular.

## Kaynaklar

Her bilgi iki etiketten birini taşır:

- **Ölçüldü**: kaydedilmiş trafikte görüldü. Temizlenmiş istek ve cevaplar [`tests/fixtures/protocol/official/`](../tests/fixtures/protocol/official/) (proxy arkasındaki resmi runner) ve [`tests/fixtures/protocol/github-act-runner/`](../tests/fixtures/protocol/github-act-runner/) dizinlerindedir. Bu dosyalardaki secret'lar, adlar ve ID'ler sahte değerlerdir.
- **Kaynak**: resmi runner'ın kaynak kodunda okundu, kaydedilmiş trafikte görülmedi. [`tests/fixtures/protocol/source/`](../tests/fixtures/protocol/source/) dizinindeki dosyalar kaynak koddan elle yazıldı ve `"measured": false` alanını taşır.

Kaynak bağlantıları şu commit'leri gösterir:

- actions/runner: `d1eb12d4b115c301201de27d667284e1a80f2ab5`
- github-act-runner: `c934667526f602e5732e7072fcd53b36cf044e37`

Tablolar resmi runner'ın kayıtlarına bağlanır. github-act-runner aynı çağrıyı yaptıysa, onun kaydı kendi dizininde aynı dosya adını taşır.

Bu dokümandaki sayılar (örneğin kaç mesaj geldiği) özel kayıtlardan gelir. Fixture'lar her istek türü ve durum kodu için bir kayıt tutar.

## Host'lar

| Host | Kullanım |
| --- | --- |
| `api.github.com` | runner-registration, runner-admin kaydı, registration token'ları |
| `pipelines*.actions.githubusercontent.com` | pipelines kayıt yolu (tenant URL'si runner-registration cevabından gelir) |
| `tokenghub.actions.githubusercontent.com` | OAuth access token'ları |
| `broker.actions.githubusercontent.com` | broker session'ı ve mesajlar |
| `run-actions-{n}-azure-{region}.actions.githubusercontent.com` | run service: job alma, yenileme ve tamamlama |
| `results-receiver.actions.githubusercontent.com` | adım ve job log'ları, adım durumu, canlı log |
| `*.blob.core.windows.net` | signed URL ile log yükleme |
| `launch.actions.githubusercontent.com` | action çözümleme |

## 1. Kayıt

### 1.1 runner-registration

Runner, registration token'ı bir tenant URL'si ve bir token ile değiştirir.

- İstek: `POST https://api.github.com/actions/runner-registration`, `Authorization: RemoteAuth <registration token>` header'ı ve `{url, runner_event}` JSON gövdesi ile. `runner_event` değeri `register` veya `remove` olur. Kaynak: [src/Runner.Listener/Configuration/ConfigurationManager.cs:825-886][cm-tenant].
- Cevap: `{url, token_schema, token, use_v2_flow}`. Kaynak kod `use_v2_flow` alanını `UseRunnerAdminFlow` özelliğine bağlar ([src/Runner.Listener/Configuration/CredentialManager.cs:80-92][cred-auth]).
- **Ölçüldü**: cevapta `url`, `token_schema` (`OAuthAccessToken`) ve `token` vardı, `use_v2_flow` yoktu. Bu yüzden iki istemci de pipelines yolunu kullandı. Fixture'lar: [official](../tests/fixtures/protocol/official/post-actions-runner-registration-200.json), [github-act-runner](../tests/fixtures/protocol/github-act-runner/post-actions-runner-registration-200.json).
- Yolu `use_v2_flow` değeri seçer: false veya alan yoksa pipelines yolu (1.2), true ise runner-admin yolu (1.3). Kaynak: [src/Runner.Listener/Configuration/ConfigurationManager.cs:152-157][cm-select].

Registration token bir personal access token ile de alınabilir: `POST https://api.github.com/{repos/{owner}/{repo}|orgs/{org}|enterprises/{enterprise}}/actions/runners/registration-token`, HTTP basic auth ile (kullanıcı adı `github`). Kayıt silme akışı `remove-token` kullanır. **Kaynak**: [src/Runner.Listener/Configuration/ConfigurationManager.cs:738-823][cm-pat], cevap `{token, expires_at}` ([src/Runner.Listener/Configuration/CredentialManager.cs:70-77][cred-token]). Fixture: [source/post-repos-actions-runners-registration-token.json](../tests/fixtures/protocol/source/post-repos-actions-runners-registration-token.json).

### 1.2 Pipelines yolu (ölçüldü)

Bütün çağrılar 1.1'deki tenant URL'sine `Authorization: Bearer <1.1'deki token>` ile gider.

| Adım | İstek | Cevap | Fixture |
| --- | --- | --- | --- |
| Bağlantı kontrolü | `GET {tenant}/_apis/connectionData?connectOptions&lastChangeId&lastChangeId64` | 200, `{deploymentId, deploymentType, instanceId, locationServiceData}` | [official](../tests/fixtures/protocol/official/get-apis-connectionData-200.json) |
| Runner grupları | `GET {tenant}/_apis/distributedtask/pools?poolType=Automation` | 200, `{count, value}` | [official](../tests/fixtures/protocol/official/get-apis-distributedtask-pools-200.json) |
| Mevcut runner (pool `0` bütün pool'larda arar) | `GET {tenant}/_apis/distributedtask/pools/0/agents?agentName&includeCapabilities` | 200, `{count, value}` | [official](../tests/fixtures/protocol/official/get-apis-distributedtask-pools-agents-200.json) |
| Runner ekleme | `POST {tenant}/_apis/distributedtask/pools/{pool}/agents` | 200, agent | [official](../tests/fixtures/protocol/official/post-apis-distributedtask-pools-agents-200.json) |
| Mevcut runner bulundu (`--replace`) | `GET {tenant}/_apis/distributedtask/pools/0/agents?agentName&includeCapabilities` | 200, `{count: 1, value: [agent]}` | [official](../tests/fixtures/protocol/official/get-apis-distributedtask-pools-agents-200-existing.json) |
| Runner değiştirme (`--replace`) | `PUT {tenant}/_apis/distributedtask/pools/{pool}/agents/{id}` | 200, agent | [official](../tests/fixtures/protocol/official/put-apis-distributedtask-pools-agents-200.json) |

- Runner ekleme isteğinin gövdesi: `labels, maxParallelism, createdOn, authorization.publicKey{exponent, modulus}, id, name, version, osDescription, ephemeral, disableUpdate, status, provisioningState`.
- Değiştirme (**ölçüldü**): arama aynı adda bir runner bulursa ve `--replace` verildiyse runner bulunan agent ile `PUT` gönderir. `id`, `name`, `createdOn`, `enabled`, `status` ve `provisioningState` sunucudan gelen değerle kalır. Yeni değer alanlar: `labels`, `maxParallelism` 1, `authorization.publicKey` (yalnız yeni key; `clientId` gönderilmez), `version`, `osDescription`, `ephemeral` ve `disableUpdate`. Sunucu cevabında olup agent türünde olmayan alanlar (`queueName`, `runnerGroupId`, `currentParallelism`, `isVirtual`, `isElastic`, `owningTenant`, `runnerGroupName`) gönderilmez. `--replace` yoksa unattended kayıt hata verir ([src/Runner.Listener/Configuration/ConfigurationManager.cs:277-337][cm-replace], [src/Runner.Listener/Configuration/ConfigurationManager.cs:640-674][cm-update]).
- Runner kayıttan önce 2048 bitlik bir RSA key üretir ([src/Runner.Listener/Configuration/RSAFileKeyManager.cs:21-26][rsa]). Public kısmı `authorization.publicKey` alanında gönderilir.
- Cevap `authorization{authorizationUrl, clientId, publicKey}` ve `properties` alanlarını taşır. **Ölçülen** property'ler: `ServerUrl`, `ServerUrlV2`, `UseV2Flow` (true) ve `RequireFipsCryptography` (true).
- `properties` içindeki `ServerUrlV2` ve `UseV2Flow`, bu yoldan kaydedilen runner için broker'ı açar ([src/Runner.Listener/Configuration/ConfigurationManager.cs:426-438][cm-props]). `clientId`, `authorizationUrl` ve `RequireFipsCryptography` OAuth credential'ı olur ([src/Runner.Listener/Configuration/ConfigurationManager.cs:394-420][cm-cred]).
- Çağrıların kaynağı: [src/Runner.Listener/Configuration/ConfigurationManager.cs:218-273][cm-pools] ve [src/Runner.Listener/Configuration/ConfigurationManager.cs:338-368][cm-add].

### 1.3 Runner-admin yolu (kaynak)

Bütün çağrılar `api.github.com` adresine `Authorization: RemoteAuth <registration token>` ile gider ([src/Runner.Common/RunnerDotcomServer.cs:121][dot-auth]). Entity URL'si `repos/{owner}/{repo}/actions`, `orgs/{org}/actions` veya `enterprises/{enterprise}/actions` olur ([src/Runner.Common/RunnerDotcomServer.cs:179-225][dot-entity]).

| Adım | İstek | Kaynak | Fixture |
| --- | --- | --- | --- |
| Runner grupları | `GET {entity}/runner-groups`, cevap `{total_count, runner_groups[{id, name, default, is_hosted}]}` | [src/Runner.Common/RunnerDotcomServer.cs:52-57][dot-groups] | [source](../tests/fixtures/protocol/source/get-actions-runner-groups.json) |
| Mevcut runner | `GET {entity}/runners?name={name}`, cevap `{total_count, runners}` | [src/Runner.Common/RunnerDotcomServer.cs:45-50][dot-byname] | [source](../tests/fixtures/protocol/source/get-actions-runners-by-name.json) |
| Runner ekleme | `POST https://api.github.com/actions/runners/register`, gövde `{url, group_id, name, version, updates_disabled, ephemeral, labels, public_key}`; `--replace` ile ayrıca `runner_id` ve `replace` | [src/Runner.Common/RunnerDotcomServer.cs:69-104][dot-register] | [source](../tests/fixtures/protocol/source/post-actions-runners-register.json) |

- `public_key`, public key'in .NET RSA XML biçimidir ([src/Runner.Listener/Configuration/ConfigurationManager.cs:202-210][cm-key]).
- Cevap `{id, name, authorization{authorization_url, legacy_authorization_url, server_url, client_id}}` biçimindedir ([src/Sdk/DTWebApi/WebApi/Runner.cs:6-67][runner-contract]). Runner `server_url` değerini `ServerUrlV2` olarak saklar ve broker'ı açar ([src/Runner.Listener/Configuration/ConfigurationManager.cs:345-363][cm-admin]).

### 1.4 JIT yapılandırması (kaynak)

`--jitconfig`, bir JSON nesnesinin base64 biçimini alır. Her key bir dosya adıdır, her değer dosya içeriğinin base64 biçimidir. Runner nesneyi çözer ve her dosyayı yazar ([src/Runner.Listener/Runner.cs:234-256][jit]). Dosyalar `.runner`, `.credentials` ve `.credentials_rsaparams` olur. Ölçüldü: generate-jitconfig cevabında `.runner` içindeki her değer bir JSON string'idir (`"AgentId": "<rakamlar>"`, `"Ephemeral": "True"`, `"UseV2Flow": "true"`) ve `PoolName` null'dır. Json.NET bu metni `RunnerSettings` içindeki sayı ve bool alanlarının tipine çevirir. Sentetik değerli fixture: [source/jitconfig.json](../tests/fixtures/protocol/source/jitconfig.json).

## 2. Access token

Runner, OAuth client credentials grant ve imzalı bir JWT ile kısa ömürlü bir access token alır.

- İstek: `POST {authorizationUrl}`, form alanları `grant_type=client_credentials`, `client_assertion_type=urn:ietf:params:oauth:client-assertion-type:jwt-bearer` ve `client_assertion=<JWT>`. Alan adları: [src/Sdk/WebApi/WebApi/OAuth/VssOAuthConstants.cs:23-54][oauth-const].
- **Ölçülen** URL: `https://tokenghub.actions.githubusercontent.com/_apis/oauth2/token/{id}`.
- JWT: **ölçülen** header `{alg, typ}`, claim'ler `aud, exp, iss, jti, nbf, sub`. Token beş dakika geçerlidir ([src/Sdk/WebApi/WebApi/OAuth/VssOAuthJwtBearerAssertion.cs:137-147][jwt-life]).
- Algoritma: kaynak kod `RequireFipsCryptography` true ise PS256, değilse RS256 ile imzalar ([src/Sdk/WebApi/WebApi/VssSigningCredentials.cs:93-188][signing]). **Ölçüldü**: `RequireFipsCryptography` true idi ve JWT PS256 kullandı.
- Cevap: `{access_token, expires_in, token_type}`. Fixture: [official](../tests/fixtures/protocol/official/post-apis-oauth2-token-200.json).
- İstek, `.credentials` dosyasında varsa `oauthEndpointUrl` adresine, yoksa `authorizationUrl` adresine gider. JWT audience her zaman `authorizationUrl` olur ([src/Runner.Listener/Configuration/OAuthCredential.cs:25-52][oauth-cred]).
- Hata (**kaynak**): JSON gövdeli bir 400, 200 gibi okunur. `access_token` olmayan ve `{error, error_description}` taşıyan gövde bir OAuth hatasıdır. `invalid_client`, kaydın sunucudan silindiğini gösterir; "Current server time is" içeren bir `error_description`, yerel saatin yanlış olduğunu gösterir ([src/Sdk/WebApi/WebApi/OAuth/VssOAuthTokenHttpClient.cs:86-102][oauth-http], [src/Runner.Listener/BrokerMessageListener.cs:189-210][bml-session-error]). Fixture: [source](../tests/fixtures/protocol/source/post-apis-oauth2-token-400.json). Başka bir status token cevabı değildir.
- Yeniden deneme (**kaynak**): 429, 500, 502, 503, 504 ve geçici ağ hatalarında, üstel VSS beklemesiyle altı deneme ([src/Sdk/WebApi/WebApi/OAuth/VssOAuthTokenHttpClient.cs:104-136][oauth-http]).
- Yenileme (**kaynak**): runner token'ı saklar ve `expires_in` değerine bakmaz. Yeniden bağlandığında (her session denemesi, yeniden denenen her poll, bir `ForceTokenRefresh` mesajı) ve bir 401'den sonra yeni token alır: istek yeni token ile bir kez daha gönderilir, ikinci 401 isteği bitirir ([src/Sdk/Common/Common/Authentication/IssuedTokenProvider.cs:215-230][token-cache], [src/Sdk/Common/Common/RawHttpMessageHandler.cs:175-214][raw-401]).

## 3. Broker session'ı

Bütün broker çağrıları `Authorization: Bearer <access token>` ve `ServerUrlV2` temel adresini kullanır.

- Açma: `POST {broker}/session`, gövde `{sessionId, ownerName, agent{id, name, version, osDescription, ephemeral, status, provisioningState}, useFipsEncryption, brokerSession}`. **Ölçülen** cevap 201 `{sessionId, ownerName, assignmentQueued, brokerSession}`. Kaynak: [src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:139-168][broker-session]. Fixture: [official](../tests/fixtures/protocol/official/post-session-201.json). **Ölçülen** hata: gövdesiz 401 ([github-act-runner](../tests/fixtures/protocol/github-act-runner/post-session-401.json)).
- Yeni bir session isteği `sessionId` değerini `Guid.Empty` (`00000000-0000-0000-0000-000000000000`) olarak gönderir, çünkü runner bu alanı hiç doldurmaz ([src/Runner.Listener/BrokerMessageListener.cs:107-110][bml-session-new]). Aynı fixture'da **ölçüldü**.
- Açma hataları (**kaynak**): 403 erişim reddidir, 409 session çakışmasıdır. Diğer her hata düz bir hatadır ([src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:139-168][broker-session]).
- Kapatma: `DELETE {broker}/session?sessionId={id}`, **ölçülen** 204. Kaynak: [src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:191-213][broker-delete]. Fixture: [official](../tests/fixtures/protocol/official/delete-session-204.json). Runner 30 saniye sonra vazgeçer ([src/Runner.Listener/BrokerMessageListener.cs:252][bml-delete]).
- **Ölçüldü**: resmi runner `wss://broker.actions.githubusercontent.com/_ws/ping.sock` websocket'ini açtı (101) ve hiç frame gönderilmedi. Fixture: [official](../tests/fixtures/protocol/official/get-ws-ping-sock-101.json).

## 4. Mesajlar

### 4.1 Mesaj bekleme

`GET {broker}/message?sessionId&status&runnerVersion&os&architecture&disableUpdate` bir long poll çağrısıdır ([src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:60-137][broker-message]).

- Runner boştayken `status` değeri `Online`, job çalıştırırken `Busy` olur. Resmi runner ile **ölçüldü**: `Online` ile 14 çağrı (11'i job isteği döndürdü, 2'si 202 döndürdü, 1'inin cevabı yoktu) ve `Busy` ile 20 çağrı (8'i iptal mesajı döndürdü, 1'i 202 döndürdü, 11'inin cevabı yoktu).
- **Ölçüldü** (github.com, OpenRunner, ilk poll'undan itibaren `Busy` ile poll eden bir probe build'i): boştaki bir runner job almadı ve job 160 saniye kuyrukta kaldı. Job'ı `Online` ile yapılan ilk çağrı aldı.
- **Ölçüldü** (github.com, 1a8db64 commit'indeki OpenRunner, tek süreçteki üç kayıt için ortak bir job sınırı 1, her job'ı 150 sn tutan bir test build'i; sınır sonra kaldırıldı): boştaki kayıtlar önce `Online` ile, sınır dolunca `Busy` ile poll etti. Broker onlara `Busy` poll'larında da job verdi. İlk koşuda iki job'ın ikisi de ilk `Busy` poll'una geldi. İkinci koşuda bir job, her kaydın `Busy` poll'u 202 döndükten sonra yapılan bir `Busy` poll'una geldi. GitHub her job'ı acquire edildiği anda başlamış gösterdi. Bu yüzden acquire ile işin başlaması arasındaki süre job süresine girer.
- **Ölçüldü** (github.com, 9f40d2d commit'indeki OpenRunner, tek süreçte üç repo'da üç kayıt, her job'ı 150 sn tutan bir test build'i): üç repo'da aynı anda başlatılan üç job 5 sn içinde üç kayda gitti ve birlikte çalıştı. Birinci repo'da yaklaşık 50 sn sonra başlatılan ikinci job, o kayıt kendi job'ını çalıştırıp `Busy` ile poll ederken yaklaşık 2 dakika kuyrukta kaldı. O kaydın `Busy` poll'larına mesaj gelmedi. Job, ilk job tamamlandıktan 0,7 sn sonra aynı kayda bir `Online` poll'unda geldi. İlk job iptal edilmedi.
- OpenRunner sapması (runner davranışı değildir): tek bir süreç birden çok kayda hizmet eder. Her kayıt, tek bir runner süreci gibi aynı anda tek job çalıştırır ve bu sırada `Busy` bildirir. Bütün kayıtlar için ortak bir sınır yoktur. Bekleyen bir poll, kaydının job'ı başlayınca veya bitince tekrar gönderilir.
- 200: `{messageId, messageType, body}` envelope'u. `body` bir JSON string'idir. Fixture: [official](../tests/fixtures/protocol/official/get-message-200-RunnerJobRequest.json).
- 202: mesaj yok; runner tekrar sorar. Fixture: [official](../tests/fixtures/protocol/official/get-message-202.json).
- Bağlantı kapanırsa çağrı cevapsız bitebilir. Fixture: [official](../tests/fixtures/protocol/official/get-message-none.json).
- **Ölçüldü**: mesaj gövdeleri şifresiz düz JSON idi.
- Gövde (**kaynak**): `application/json` gövdesi olmayan başarılı bir cevap mesaj değildir. Ayrıştırılamayan bir JSON gövdesi de mesaj değildir, çünkü runner parser hatasını yok sayar. Yanlış tipte bir üye hatadır. Eksik veya null bir üye varsayılan değerini alır ([src/Sdk/WebApi/WebApi/RawHttpClientBase.cs:261-288][raw-read]).
- Yeniden deneme (**kaynak**): runner bir mesaj bekleme çağrısını en çok beş kez gönderir ve denemeler arasında 5 ile 15 saniye bekler. 401, erişim reddi, `RunnerNotFound`, `HostedRunnerDeprovisioned` ve `RunnerSessionInvalid` yeniden denenmez ([src/Runner.Common/RunnerService.cs:85-110][retry-request], [src/Runner.Common/BrokerServer.cs:223-231][broker-retry]).

### 4.2 Mesaj türleri

Runner işi `messageType` değerine göre yönlendirir ([src/Runner.Listener/Runner.cs:607-821][dispatch]).

| `messageType` | Gövde | Etiket | Fixture |
| --- | --- | --- | --- |
| `RunnerJobRequest` | `{billing_owner_id, run_service_url, runner_request_id, should_acknowledge}` ([src/Runner.Listener/RunnerJobRequestRef.cs:8-18][jobref]) | Ölçüldü | [official](../tests/fixtures/protocol/official/get-message-200-RunnerJobRequest.json), [github-act-runner](../tests/fixtures/protocol/github-act-runner/get-message-200-RunnerJobRequest.json) |
| `JobCancellation` | `{jobId, timeout}` ([src/Sdk/DTWebApi/WebApi/JobCancelMessage.cs:11-35][cancel]) | Ölçüldü | [official](../tests/fixtures/protocol/official/get-message-200-JobCancellation.json) |
| `RunnerRefresh` | `{target_version, download_url, sha256_checksum, os}` ([src/Sdk/DTWebApi/WebApi/RunnerRefreshMessage.cs:12-41][refresh]) | Kaynak | [source](../tests/fixtures/protocol/source/get-message-200-RunnerRefresh.json) |
| `RunnerRefreshConfig` | `{runnerQualifiedId, configType, serviceType, configRefreshURL}` ([src/Sdk/DTWebApi/WebApi/RunnerRefreshConfigMessage.cs:11-52][refresh-config]) | Kaynak | [source](../tests/fixtures/protocol/source/get-message-200-RunnerRefreshConfig.json) |
| `BrokerMigration` | `{brokerBaseUrl}` ([src/Runner.Listener/MessageListener.cs:264-269][migration]) | Kaynak | [source](../tests/fixtures/protocol/source/get-message-200-BrokerMigration.json) |
| `ForceTokenRefresh` | okunmaz ([src/Runner.Listener/Runner.cs:791-795][force-refresh]) | Kaynak | [source](../tests/fixtures/protocol/source/get-message-200-ForceTokenRefresh.json) |
| `RunnerShutdown` | `{reason}` ([src/Sdk/DTPipelines/Pipelines/RunnerShutdownMessage.cs:9-35][shutdown]) | Kaynak | [source](../tests/fixtures/protocol/source/get-message-200-RunnerShutdown.json) |

`RunnerJobRequest`, run service'in job isteğidir ([src/Runner.Common/Util/MessageUtil.cs:8-11][msgutil]).

### 4.3 Acknowledge

`should_acknowledge` true ise runner, job'ı almadan önce job isteğini acknowledge eder ([src/Runner.Listener/Runner.cs:690-712][ack-call]).

- İstek: `POST {broker}/acknowledge?sessionId&status&runnerVersion&os&architecture`, gövde `{runnerRequestId}`. Kaynak: [src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:215-283][broker-ack].
- **Ölçüldü**: her job isteğinde `should_acknowledge` true idi ve her acknowledge 200 döndürdü. Fixture: [official](../tests/fixtures/protocol/official/post-acknowledge-200.json).
- **Kaynak**: runner acknowledge çağrısını yeniden denemez ve beş saniye sonra vazgeçer ([src/Runner.Common/BrokerServer.cs:84-90][broker-ack-server], [src/Runner.Listener/BrokerMessageListener.cs:435][bml-ack]).

### 4.4 Broker hataları

Başarısız bir mesaj bekleme veya acknowledge çağrısı `{source, errorKind, statusCode, errorMessage}` gövdesi taşıyabilir ([src/Sdk/RSWebApi/Contracts/BrokerError.cs][broker-error], türler [src/Sdk/RSWebApi/Contracts/BrokerErrorKind.cs][broker-kinds] dosyasında). Runner `errorKind` değerini yalnızca `source` değeri `actions-broker-listener` olduğunda okur ([src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:285-304][broker-parse]). Mesaj bekleme çağrısı `RunnerNotFound`, `RunnerVersionTooOld`, `HostedRunnerDeprovisioned` ve `RunnerSessionInvalid` türlerini okur ([src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:116-134][broker-errors]). Acknowledge çağrısı `AcknowledgeJobNotFound` ve `RunnerNotFound` türlerini okur ([src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:271-280][broker-ack-errors]). Diğer her hata gövdesi düz bir hatadır. 401 bu adıma hiç ulaşmaz, çünkü message handler isteği daha önce bitirir ([src/Sdk/Common/Common/RawHttpMessageHandler.cs:175-214][raw-401]).

| `errorKind` | Runner'ın yaptığı | Etiket | Fixture |
| --- | --- | --- | --- |
| `RunnerSessionInvalid` | session'ın süresi doldu; yeni session açılır | Ölçüldü, durum 400 | [github-act-runner](../tests/fixtures/protocol/github-act-runner/get-message-400-RunnerSessionInvalid.json) |
| `RunnerNotFound` | kayıt silinmiş | Kaynak | [source](../tests/fixtures/protocol/source/get-message-error-RunnerNotFound.json) |
| `RunnerVersionTooOld` | erişim reddedilir; bildirilen `runnerVersion` çok eski | Kaynak | [source](../tests/fixtures/protocol/source/get-message-error-RunnerVersionTooOld.json) |
| `HostedRunnerDeprovisioned` | yalnızca GitHub'ın kendi runner'ları | Kaynak | [source](../tests/fixtures/protocol/source/get-message-error-HostedRunnerDeprovisioned.json) |
| `AcknowledgeJobNotFound` | yalnızca acknowledge; job isteği artık yok | Kaynak | [source](../tests/fixtures/protocol/source/post-acknowledge-error-AcknowledgeJobNotFound.json) |

**Ölçüldü**: süresi dolmuş token ile yapılan mesaj bekleme çağrısı gövdesiz 401 döndürdü ([github-act-runner](../tests/fixtures/protocol/github-act-runner/get-message-401.json)).

### 4.5 Config yenileme (kaynak)

`RunnerRefreshConfig` mesajı gelince runner `.runner` veya `.credentials` dosyasını yeni sürümüyle değiştirir ([src/Runner.Listener/RunnerConfigUpdater.cs][config-updater]). İki çağrı da kaydın token'ı ile pipelines sunucusuna (`ServerUrl`) gider ([src/Runner.Common/RunnerServer.cs:321-332][refresh-server]). Runner `configRefreshURL` adresine hiç istek göndermez. Yollar kayıtlı location verisinden alınmıştır.

| Adım | İstek | Cevap | Fixture |
| --- | --- | --- | --- |
| Yenileme | `POST {tenant}/_apis/distributedtask/agents/{agentId}/runnerconfigrefresh/{runner\|credentials}`, gövde: mevcut dosyanın base64'ü, JSON string olarak ([src/Sdk/DTGenerated/Generated/TaskAgentHttpClientBase.cs:840-860][refresh-call]) | `{count, value}`; `value` yeni dosyanın base64'üdür. SDK string cevabı koleksiyon olarak okur ([src/Sdk/WebApi/WebApi/VssHttpClientBase.cs:756-793][vss-read]) | [source](../tests/fixtures/protocol/source/post-apis-distributedtask-agents-runnerconfigrefresh-200.json) |
| Değişiklik yok | aynı istek | boş `value`; null veya eksik `value` ya da içeriksiz cevap da aynı anlamdadır | [source](../tests/fixtures/protocol/source/post-apis-distributedtask-agents-runnerconfigrefresh-200-unchanged.json) |
| Telemetri | `PUT {tenant}/_apis/distributedtask/pools/{poolId}/agents/{agentId}/updates?currentState=RefreshConfig&updateTrace={metin}`, gövde yok; sorgu değerleri `Uri.EscapeDataString` gibi kodlanır ([src/Sdk/DTGenerated/Generated/TaskAgentHttpClientBase.cs:805-829][updates-call]) | runner (`TaskAgent`) | [source](../tests/fixtures/protocol/source/put-apis-distributedtask-pools-agents-updates-200.json) |

İki çağrı da preview API sürümü ister, çünkü iki location kaydının da yayımlanmış sürümü yoktur ([src/Sdk/WebApi/WebApi/VssHttpClientBase.cs:970-995][vss-negotiate]); header'ların tam değerleri fixture'lardadır. İçeriği olan bir cevap `application/json` olmalıdır.

**Ölçüldü** (github.com, repo runner'ı olarak OpenRunner, iki çağrı `RunnerRefreshConfig` mesajı gelmeden gönderildi): update-state çağrısı başarılı döndü. Yenileme çağrısı `application/json; charset=utf-8` ile 200 ve `{count, value}` wrapper'ını döndürdü; `count`, `value` uzunluğuna eşitti. `runner` ve `credentials` için `value`, gönderilen dosyanın base64'ünün bayt bayt aynısıydı. Credentials içinde `authorizationUrlV2` yoktu.

### 4.6 Auth migration (kaynak)

Runner broker token'larını ikinci bir token URL'sinden, `.credentials` içindeki `authorizationUrlV2` adresinden alabilir. Kayıtlı trafiğin hiçbirinde bu key veya `EnableAuthMigrationByDefault` yok. Bu yüzden bu bölüm yalnız kaynağa dayanır.

- Durum: migration kapalı başlar. OAuth `.credentials` içinde `EnableAuthMigrationByDefault` key'i varsa baştan açılır. Yalnız key'in varlığına bakılır, değerine bakılmaz ([src/Runner.Listener/Runner.cs:318-325][am-start]). `.credentials` için gelen bir config yenilemesi, yeni dosyada `authorizationUrlV2` varsa migration'ı açar, yoksa 365 gün erteler ([src/Runner.Listener/RunnerConfigUpdater.cs][config-updater]).
- Erteleme: erteleme migration'ı süresi dolana kadar kapatır. İlk açılıştan sonra bir zamanlayıcı 60 saniyede bir kontrol eder ve süre dolunca migration'ı yeniden açar ([src/Runner.Common/HostContext.cs:225-287][am-state]).
- Kimlik bilgisi: migration açıkken ve `authorizationUrlV2` boş değilken bu URL `authorizationUrl` yerine geçer. JWT audience'ı olur, `oauthEndpointUrl` yoksa token URL'si de olur ([src/Runner.Listener/Configuration/OAuthCredential.cs:25-52][oauth-cred]). OAuth şemalı bir `.credentials_migrated` dosyası bunun için `.credentials` yerine geçer ([src/Runner.Listener/Configuration/CredentialManager.cs:53-58][am-migrated]).
- Kim neyi kullanır: broker session'ı ve poll'lar ile job acquire V2 kimlik bilgisini kullanır. Pipelines sunucusu V1 kimlik bilgisinde kalır ([src/Runner.Listener/BrokerMessageListener.cs:94-124][am-creds], [src/Runner.Listener/Runner.cs:726-731][am-acquire]). İlk session'ı açıldıktan sonra broker, durumdaki her değişiklikten sonra sıradaki poll'dan önce V2 kimlik bilgisini yeniden yükler ([src/Runner.Listener/BrokerMessageListener.cs:146-153, 290-298, 545-551][am-reload]).
- Migration açıkken hatalar: başarısız bir session veya poll yeniden denenir ve migration'ı 60 dakika erteler. 401, erişim reddi, `RunnerNotFound` ve `invalid_client` için durdurma kuralları uygulanmaz. `HostedRunnerDeprovisioned` runner'ı yine durdurur. 404, 409 veya 422 dışında başarısız bir acquire de migration'ı erteler ([src/Runner.Listener/BrokerMessageListener.cs:189-236, 329-393][am-errors], [src/Runner.Listener/Runner.cs:745-757][am-acquire-error]).
- Telemetri: her değişiklik `"{UTC zaman, O biçimi}: {trace}"` olarak kuyruğa girer. İlk değişiklikten 60 saniye sonra kuyruk, 4.5'teki telemetri çağrısıyla tek tek ve 10 saniye arayla gönderilir. Başarısız bir kayıt kuyruğun sonuna döner ([src/Runner.Listener/Runner.cs:924-946, 1064-1114][am-telemetry]).
- Claim kontrolü: ilk değişiklikten sonra 100 dakikada bir, migration açıkken ve iki token URL'si farklıyken runner her URL'den bir token alır. JWT claim'lerinden `owner_id`, `runner_id`, `runner_group_id`, `scale_set_id`, `is_ephemeral` ve `labels` değerlerini karşılaştırır. Adlarda büyük-küçük harf ayrımı yapılmaz. V1 token'ında değeri olan bir claim V2 token'ında aynı değerle yoksa migration 60 dakika ertelenir ([src/Runner.Listener/Runner.cs:948-1062][am-claims]).

## 5. Job

Runner job'ı, job isteğindeki `run_service_url` adresinden `Authorization: Bearer <access token>` ile alır. Yenileme ve tamamlama çağrıları job mesajındaki `SystemVssConnection` endpoint'inin URL'sine gider. Bearer token olarak bu endpoint'in `AccessToken` parametresi kullanılır ([src/Runner.Listener/JobDispatcher.cs:1244-1250][job-connection]). Kaydedilen job'da iki URL aynıdır.

**Ölçüldü**: resmi runner 11 acquire çağrısının her birinden önce yeni bir access token istedi, çünkü her acquire için kimlik bilgisini yeniden yükler ([src/Runner.Listener/Runner.cs:726-731][am-acquire]).

| Çağrı | İstek gövdesi | Cevap | Kaynak | Fixture |
| --- | --- | --- | --- | --- |
| `POST {run_service_url}/acquirejob` | `{jobMessageId, runnerOS, billingOwnerId}` | 200, job mesajı | [src/Sdk/RSWebApi/RunServiceHttpClient.cs:70-121][rs-acquire] | [official](../tests/fixtures/protocol/official/post-acquirejob-200-basic.json) |
| `POST {job url}/renewjob` | `{planId, jobId}` | 200, `{lockedUntil}` | [src/Sdk/RSWebApi/RunServiceHttpClient.cs:184-229][rs-renew] | [official](../tests/fixtures/protocol/official/post-renewjob-200.json) |
| `POST {job url}/completejob` | `{planId, jobId, conclusion, outputs, stepResults, annotations, telemetry, billingOwnerId}` | 204 | [src/Sdk/RSWebApi/RunServiceHttpClient.cs:123-182][rs-complete] | [official](../tests/fixtures/protocol/official/post-completejob-204.json) |

- **Kaynak**: hata gövdesi, hatayı yalnız `source` alanı `actions-run-service` olduğunda adlandırır. Hata bu durumda HTTP durumundan değil, `statusCode` alanından okunur ([src/Sdk/RSWebApi/RunServiceHttpClient.cs:237-258][rs-error]). acquirejob 404, 409 ve 422'yi okur. renewjob ve completejob 404'ü okur.
- **Kaynak**: her çağrı `RetryRequest` ile gider: en çok 5 deneme, aralarında 5-15 saniye. acquirejob 404, 409 veya 422'den sonra tekrarlanmaz. renewjob 404'ten sonra, completejob 401 veya 404'ten sonra tekrarlanmaz ([src/Runner.Common/RunServer.cs:63-102][run-server]).
- **Kaynak**: worker başlayamazsa runner job'ı `conclusion` `failed` ile tamamlar. Outputs ve step results null olur, issue'dan üretilen tek bir annotation gönderilir ([src/Runner.Listener/JobDispatcher.cs:1208-1226][force-fail]). `CompleteJobRequest` null alanları yazmaz. Json.NET enum adlarını camel case yazar; kaydedilen `"conclusion":"succeeded"` bunu gösterir.
- **Kaynak**: tamamlanan bir adımın execution context'i için `stepResults` alanı `external_id`, `number`, `name`, `action_name`, `ref`, `type`, `status`, `conclusion`, `started_at`, `completed_at` (UTC ISO 8601, sondaki sıfırları kırpılmış 7 kesir hanesi ve `Z`) ile tür başına en çok 10 boşluk dışı issue'dan üretilen `annotations` bilgisini taşır ([src/Runner.Worker/ExecutionContext.cs:565-596][complete-steps]). Job düzeyindeki issue'lar yalnız `actions_send_job_level_annotations` değeri `true` iken `annotations` alanına girer ([:598-615][complete-annotations]). `outputs` alanı, değerlendirilmiş boş olmayan ve gizli bilgi içermeyen `jobOutputs` girdilerini `{value, isSecret}` biçiminde taşır ([src/Runner.Worker/JobExtension.cs:803-830][complete-outputs]); `telemetry` boşsa gövdeden düşürülür ([src/Runner.Worker/JobRunner.cs:318-333][complete-body]).
- **Kaynak**, host job hook'ları: `ACTIONS_RUNNER_HOOK_JOB_STARTED` veya `ACTIONS_RUNNER_HOOK_JOB_COMPLETED` ayarlıysa runner `always()` koşuluyla doğrudan host üzerinde `"Set up runner"` (container başlatmadan önce) ve `"Complete runner"` (container durdurulmadan önce kaydedildiği için LIFO post-job sırasında önce container durdurulur, sonra `"Complete runner"` çalışır) adımlarını ekler ([src/Runner.Worker/JobExtension.cs:304-332][hooks-ext], [:573-582][hooks-post], [src/Runner.Worker/JobHookProvider.cs:38-93][hooks-provider]). OpenRunner, `"Set up runner"` başarısız olursa `"Initialize containers"` adımını atlar.
- OpenRunner sapmaları (runner davranışı değildir):
  - `fork_pull_requests_disabled` listesinde adı bulunan kayıtlarda `github.event.pull_request.head.repo.fork == true` olan job'ları container açmadan reddeder.
  - `"Stop containers"` adımında host workspace dizinini temizler (`docker exec --user 0`, gerekirse tek seferlik `docker run --rm --user 0` container'ı ile) ve host üzerinde dizinin boş olduğunu doğrular.
- **Kaynak**, macOS (Apple Silicon `ARM64`) ve Linux (`X64`, `ARM64`) çalışma modları: OpenRunner macOS üzerinde `os = "macOS"` (`self-hosted,macOS,ARM64`), Linux üzerinde `os = "Linux"` (`self-hosted,Linux,<arch>`) ve `acquirejob` çağrısında buna uygun `runnerOS` gönderir. Varsayılan `execution_mode = "auto"` altında düz job'lar Docker olmadan host üzerinde çalışır (`"Initialize containers"` ve `"Stop containers"` açılmaz): macOS sabitlenmiş `darwin-arm64` Node.js sürümlerini (`node20_darwin`, `node24_darwin`), Linux ise host `glibc`/`musl` tespitine göre (`/lib/ld-musl-*.so.1`) Linux Node.js sürümlerini (`node20`/`node24` veya `node20_alpine`/`node24_alpine`) kullanır. `jobContainer` veya boş olmayan `jobServiceContainers` tanımlayan job'lar Docker container moduna geçer (yalnız `services:` varsa `default_image` kullanılır ve macOS'ta bulunmayan `/proc/1/cgroup` atlanır) ve `uses:` Docker/Dockerfile action'ları `docker` CLI ile çalışır. `execution_mode = "container"` ayarı tüm job'ları Docker container içinde yürütür. `execution_mode = "host"` altında macOS resmi runner ile eşleşen `"Container operations are only supported on Linux runners"` ([src/Runner.Worker/ContainerOperationProvider.cs:51][container-ops-linux]) ve `"Container action is only supported on Linux"` ([src/Runner.Worker/Handlers/ContainerActionHandler.cs:36][container-action-linux]) hatalarını, Linux ise `"Container operations are disabled in host execution mode"` ve `"Container action is disabled in host execution mode"` hatalarını döndürür. Başlangıç temizliği her kaydın `execution_mode` ayarına uyar: `host` Docker'ı hiç çağırmaz, `auto` Docker erişilebilirse etiketli stale container ve network'leri temizler (yoksa uyarı üretmez), `container` Docker yoksa uyarır; tüm modlar `_actions` ve `_tool` dizinlerini koruyup `_temp` ve eski workspace'leri temizler.

- Job mesajının üst düzey alanları arasında `billingOwnerId, contextData, defaults, environmentVariables, fileTable, jobContainer, jobDisplayName, jobId, jobName, jobOutputs, jobServiceContainers, lockedUntil, mask, messageType` bulunur. Kaydedilen her job için fixture: [basic](../tests/fixtures/protocol/official/post-acquirejob-200-basic.json), [secrets](../tests/fixtures/protocol/official/post-acquirejob-200-secrets.json), [producer](../tests/fixtures/protocol/official/post-acquirejob-200-producer.json), [consumer](../tests/fixtures/protocol/official/post-acquirejob-200-consumer.json), [container](../tests/fixtures/protocol/official/post-acquirejob-200-container.json), [services](../tests/fixtures/protocol/official/post-acquirejob-200-services.json), [action](../tests/fixtures/protocol/official/post-acquirejob-200-action.json), [long](../tests/fixtures/protocol/official/post-acquirejob-200-long.json), [pull-request](../tests/fixtures/protocol/official/post-acquirejob-200-pull-request.json).
- **Ölçüldü**: her adım bir `condition` metni taşır ve bu metni sunucu yazar. `if` yazmayan adımda değer `success()` olur. `if: false` `success() && (false)` olarak, `if: cancelled()` ise `cancelled()` olarak gelir. Runner metni geldiği gibi değerlendirir ve varsayılan bir koşul eklemez ([src/Runner.Worker/StepsRunner.cs:217-228][step-condition]). `id` yazmayan adımın context adı `__run`, `__run_2` diye devam eder. `uses: actions/checkout` adımının adı `__actions_checkout` olur (fixture'lar [basic](../tests/fixtures/protocol/official/post-acquirejob-200-basic.json), [long](../tests/fixtures/protocol/official/post-acquirejob-200-long.json), [action](../tests/fixtures/protocol/official/post-acquirejob-200-action.json)).
- Runner job'ı 60 saniyede bir yeniler ([src/Runner.Listener/JobDispatcher.cs:748-852][renew-loop]). İlk yenileme başarılı olmadan job'ı başlatmaz ([src/Runner.Listener/JobDispatcher.cs:380-414][renew-first]).
- **Kaynak**, yenileme hataları: 404 yenilemeyi hemen bitirir. İlk yenileme başarılı olmadan önce öteki her hata en çok 5 kez, 1 ile 10 saniye arayla tekrar denenir. Sonrasında öteki her hata, son yenilemenin `lockedUntil` değerine 5 dakika eklenen zaman geçene kadar tekrar denenir. Arka arkaya ilk 5 hatada bekleme 5 ile 15 saniye, sonrakilerde 15 ile 30 saniyedir. Başarılı bir yenileme sayacı sıfırlar ([src/Runner.Listener/JobDispatcher.cs:769-848][renew-errors]).
- **Kaynak**: yenileme job'dan önce biterse job bırakılır. Worker iptal edilir ve runner `Job {name} completed with result: Abandoned` satırını yazar ([:612-615][abandon], [:700-702][abandon-line]).
- **Kaynak**: hata dalı `request.LockedUntil` değerini okur, ama `request` null olarak tanımlanır ve hiç atanmaz ([:748-810][renew-null]). Bu yüzden ilk başarılı yenilemeden sonraki bir hata exception atar ve job bırakılır. OpenRunner kodun amacını uygular: son başarılı yenilemenin `lockedUntil` değerini tutar. Böyle bir değer yoksa ilk hata yenilemeyi bitirir.
- **Ölçüldü**: yenileme cevabındaki `lockedUntil`, `Z` ile biten ve 7 ile 9 arası kesir hanesi taşıyan bir ISO 8601 UTC zamanıdır (resmi runner: 11 cevapta 9, 1 cevapta 8; github-act-runner: 11 cevapta 9, 1 cevapta 7). Job mesajındaki `lockedUntil` zone ve kesir taşımaz. Sayım ham kayıtlarda yapıldı; temizlenmiş fixture'lar değeri değiştirir ([resmi](../tests/fixtures/protocol/official/post-renewjob-200.json), [github-act-runner](../tests/fixtures/protocol/github-act-runner/post-renewjob-200.json)).
- OpenRunner sapması (runner davranışı değildir): bir üye adını tekrarlayan yenileme cevabı reddedilir ve başarısız yenileme sayılır. Json.NET son değeri tutar ([Newtonsoft.Json JsonSerializerInternalReader.cs:2344-2444][jsonnet-populate]).
- **Kaynak**: run service job'ında listener completejob göndermez, onu worker gönderir ([:1124-1128][rs-no-complete]). Bu yüzden ilk yenileme beklenirken iptal edilen bir job completejob olmadan biter ([:401-417][cancel-first]).
- github-act-runner ile **ölçülen** hatalar: acquirejob 404 `job was canceled` ([fixture](../tests/fixtures/protocol/github-act-runner/post-acquirejob-404.json)), acquirejob 409 `job assignment is invalid: MissingKey` ([fixture](../tests/fixtures/protocol/github-act-runner/post-acquirejob-409.json)), renewjob 404 ([fixture](../tests/fixtures/protocol/github-act-runner/post-renewjob-404.json)), completejob 404 ([fixture](../tests/fixtures/protocol/github-act-runner/post-completejob-404.json)). Resmi runner bu hataların hiçbirini almadı.
- github-act-runner ile **ölçüldü**: broker aynı job için iki `RunnerJobRequest` mesajı gönderdi. Biri runner `Online` ile beklerken, öteki `Busy` ile beklerken geldi. İkinci mesajın acquirejob çağrısı 409 veya 404 döndürdü. Resmi runner her job için tek job isteği aldı.
- **Ölçüldü**: action kullanan bir job'dan önce resmi runner action'ı `POST https://launch.actions.githubusercontent.com/actions/build/{plan}/jobs/{job}/runnerresolve/actions` ile çözdü. Gövde `{actions}`, cevap `{actions, errors}`. Fixture: [official](../tests/fixtures/protocol/official/post-actions-build-jobs-runnerresolve-actions-200.json).

## 6. Log'lar ve adım durumu

Results service, `results-receiver.actions.githubusercontent.com` üzerindeki bir Twirp API'sidir. Yollar: [src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:615-623][results-paths]. Bütün çağrılar `Authorization: Bearer <token>` ile yapılan `POST` çağrılarıdır. Temel URL, `system.github.results_endpoint` job değişkenidir. Token, job mesajındaki system connection'ın `AccessToken` değeridir. İkisinden biri yoksa runner results istemcisini başlatmaz ([src/Runner.Common/JobServerQueue.cs:121-138][results-token]).

| Metot | İstek gövdesi | Cevap | Fixture |
| --- | --- | --- | --- |
| `github.actions.results.api.v1.WorkflowStepUpdateService/WorkflowStepsUpdate` | `{steps[{external_id, number, name, status, started_at, completed_at, conclusion}], change_order, workflow_job_run_backend_id, workflow_run_backend_id}` | `{ok}` | [official](../tests/fixtures/protocol/official/post-twirp-github-actions-results-api-v1-WorkflowStepUpdateService-WorkflowStepsUpdate-200.json) |
| `results.services.receiver.Receiver/GetStepLogsSignedBlobURL` | `{workflow_run_backend_id, workflow_job_run_backend_id, step_backend_id}` | `{logs_url, soft_size_limit, blob_storage_type}` | [official](../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-GetStepLogsSignedBlobURL-200.json) |
| `results.services.receiver.Receiver/CreateStepLogsMetadata` | `{workflow_run_backend_id, workflow_job_run_backend_id, step_backend_id, uploaded_at, line_count}` | `{ok}` | [official](../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-CreateStepLogsMetadata-200.json) |
| `results.services.receiver.Receiver/GetJobLogsSignedBlobURL` | `{workflow_run_backend_id, workflow_job_run_backend_id}` | `{logs_url, blob_storage_type}` | [official](../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-GetJobLogsSignedBlobURL-200.json) |
| `results.services.receiver.Receiver/CreateJobLogsMetadata` | `{workflow_run_backend_id, workflow_job_run_backend_id, uploaded_at, line_count}` | `{ok}` | [official](../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-CreateJobLogsMetadata-200.json) |
| `results.services.receiver.Receiver/GetStepSummarySignedBlobURL` | `{workflow_run_backend_id, workflow_job_run_backend_id, step_backend_id}` | `{summary_url, soft_size_limit, blob_storage_type}` | [official](../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-GetStepSummarySignedBlobURL-200.json) |
| `results.services.receiver.Receiver/CreateStepSummaryMetadata` | `{workflow_run_backend_id, workflow_job_run_backend_id, step_backend_id, uploaded_at, size}` | `{ok}` | [official](../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-CreateStepSummaryMetadata-200.json) |
| `results.services.receiver.Receiver/GetJobDiagLogsSignedBlobURL` | `{workflow_run_backend_id, workflow_job_run_backend_id}` | `{diag_logs_url, blob_storage_type}` |  |

- **Kaynak**, diagnostic log'lar: `ACTIONS_RUNNER_DEBUG` açıkken `"Complete job"`, worker diagnostic log dosyasını zip arşivler, `GetJobDiagLogsSignedBlobURL` ile `{diag_logs_url, blob_storage_type}` adresini ister ve metadata çağrısı yapmadan tek blob olarak yükler ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:85-96][results-diag-url], [:503-513][results-diag-upload], [:622][results-paths]).

- Zamanlar: `uploaded_at`, `started_at` ve `completed_at` UTC olarak `yyyy-MM-dd'T'HH:mm:ss.fffK` biçimindedir, yani üç kesir hanesi ve `Z` taşır ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:613][results-time]). **Ölçüldü**: kaydedilen her değer bu biçimdedir.
- **Ölçüldü**: `soft_size_limit` rakamlardan oluşan bir JSON string'i olarak gelir, çünkü protobuf JSON 64 bit tam sayıyı böyle yazar. Runner bu sınırı yalnız step summary boyutuyla karşılaştırır ve daha büyük bir summary'yi yüklemez. Adım ve job log'ları bu sınırla karşılaştırılmaz ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:396-412][results-limit]).
- Yükleme: `system.github.results_upload_with_sdk` job değişkeni Azure SDK yolunu seçer. Değişken yoksa runner `x-ms-blob-type` ile kendi isteğini gönderir ([src/Runner.Common/JobServerQueue.cs:137-138][results-token], [src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:226-289][results-sdk]). **Ölçüldü**: değişken ilk kayıtlardaki 11 job'ın hepsinde `true` idi. Bu job'ların bütün log'ları bir bloktan kısaydı. 69 yüklemenin her biri, sorguya ek yapılmamış tek bir `PUT {signed URL}` isteğiydi ve cevap 201'di. Header'lar `x-ms-blob-type: BlockBlob`, `If-None-Match: *`, `Content-Type: application/octet-stream`, `Accept: application/xml`, `x-ms-version`, `x-ms-client-request-id` (bir GUID) ve `x-ms-return-client-request-id: true` idi. Log yüklemelerinde ayrıca `x-ms-blob-content-type: text/plain` vardı. 67 log gövdesi byte order mark ile başlar. 2 step summary gövdesi byte order mark ile başlamaz. Fixture: [official](../tests/fixtures/protocol/official/put-root-201.json).
- Yükleme yolları (kaynak): SDK yolu yalnız değişken `true` ve `blob_storage_type` değeri `BLOB_STORAGE_TYPE_AZURE` olduğunda seçilir. Öteki yol results client üzerinden giden bir `PUT` isteğidir. Bu istek VSS retry handler'ını ve 100 sn timeout'u kullanır. `Authorization` header'ı taşımaz. `x-ms-blob-type: BlockBlob` header'ını yalnız Azure blob'unda gönderir. Log içerik türünü `Content-Type` olarak gönderir. Her 2xx cevap başarıdır ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:226-289][results-sdk]). İki yol da results token'ını göndermez. Signed URL'nin sorgusu credential'dır.
- SDK yolu (kaynak, azure-sdk-for-net içindeki [Azure.Core][az-core] ve [Azure.Storage][az-storage], bağlantıların gösterdiği commit'lerde): Runner 3 retry ayarlar, bu yüzden 4 deneme yapılır. Her deneme 30 sn sürebilir ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:198-205][results-sdk-options], [:626-627][results-sdk-constants]). Retry edilenler: her bağlantı hatası, deneme timeout'u, 408, 429, 500, 502, 503, 504 ve `x-ms-error-code` ya da `x-ms-copy-source-error-code` değeri `InternalError`, `OperationTimedOut` veya `ServerBusy` olan 4xx veya 5xx cevap. Bu karşılaştırma büyük küçük harf duyarlıdır. n. retry'dan önceki bekleme 800 ms × 2^(n-1) değerinin rastgele yüzde 80 ile 120 arasıdır ve en çok 60 sn'dir. Bekleme, sunucunun `retry-after-ms`, `x-ms-retry-after-ms` (milisaniye) veya `Retry-After` (saniye ya da HTTP tarihi) ile istediği süreden kısa olmaz. Sunucunun istediği sürenin üst sınırı yoktur. Yalnız 201 başarıdır. 409 `BlobAlreadyExists` bir hatadır ve retry edilmez. Bir yüklemenin bütün denemeleri aynı `x-ms-client-request-id` değerini taşır.
- Canlı log: job mesajı bir feed URL'si verir (`FeedStreamUrl`, [src/Runner.Common/JobServerQueue.cs:132][feed]). **Ölçüldü**: resmi runner `wss://results-receiver.actions.githubusercontent.com/_ws/ingest.sock` websocket'ini açtı (101) ve `{value, stepId, startLine, count}` biçiminde text frame'ler gönderdi. `value` log satırlarının listesidir. `startLine`, frame'deki ilk satırın adım log'undaki satır numarasıdır ([src/Runner.Worker/ExecutionContext.cs:1105][feed-line]). Kaydedilen basic job'da her adım tek frame gönderdi ve `startLine` 1 idi. `count`, runner'ın daha sonra adım log'u için gönderdiği `line_count` ile eşitti. Satırlar zaman taşımıyordu. Fixture: [official](../tests/fixtures/protocol/official/get-ws-ingest-sock-101.json).
- Log satırı: runner `{round-trip biçiminde UTC zamanı} {maskelenmiş metin}` yazar ([src/Runner.Common/Logging.cs:86][log-line]). **Ölçüldü**: kaydedilen basic run'ının indirilen log'unda ilk satır bir byte order mark ile başlar, ardından yedi kesir haneli ve `Z` ile biten bir zaman (`yyyy-MM-ddTHH:mm:ss.fffffffZ`), bir boşluk ve metin gelir.
- Log blokları (kaynak): runner her adım log'unu ve job log'unu blok dosyalarına yazar. Her satırın UTF-8 byte sayısını satır sonu olmadan sayar. Sayı 2 MiB'a ulaşınca bloğu kapatır. Sonraki blok dosyasını hemen açar ve her blok dosyası kendi byte order mark'ı ile başlar ([src/Runner.Common/Logging.cs:73-166][log-block]). Tek bloklu bir log block blob olarak gider. Çok bloklu bir log append blob olarak gider: ilk blok blob'u oluşturur ve ona ekler, sonraki her blok ekler, son blok ayrıca blob'u mühürler (seal). Her blok önce yeni bir signed URL ister. Metadata çağrısı yalnız son bloktan sonra gider ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:291-395][results-append], [:424-501][results-log-file]). SDK olmadan runner ayrı bir istek göndermez, son ekleme ile mühürler (`comp=appendblock&seal=true` ve `x-ms-blob-sealed`).
- Kuyruklar (kaynak): run service job'ı job server kuyruğunu `resultsServiceOnly: true` ile başlatır ([src/Runner.Worker/JobRunner.cs:85][queue-start]). Bu yüzden pipelines timeline çağrısı yapılmaz. Log blokları tek tüketicili tek bir FIFO kuyruğundan geçer. Her geçiş en çok 11 blok alır, sonra 1000 ms bekler. Başarısız bir yükleme log'a yazılır ve sıradaki blok yine gider ([src/Runner.Common/JobServerQueue.cs:522-610][queue-results]). Kayıt id'si job id'sine eşit olan kaydın blokları job log çağrılarına, öteki bloklar adım log çağrılarına gider. Blok dosyası, signed URL, blob ve metadata çağrıları başarılı olduktan sonra silinir ([:979-1007][queue-delete]). Adım kayıtları ikinci bir kuyruktan geçer. Her geçiş en çok 26 kayıt alır ve aynı id'nin kayıtlarını birleştirir: her alanda sonraki boş olmayan değer kazanır, sıra ve parent değişmez. Sonra 500 ms bekler ([:627-670][queue-timeline], [:779-882][queue-merge], [:33-35][queue-delays]). Başarısız bir `WorkflowStepsUpdate` log'a yazılır ve tekrar gönderilmez ([:701-720][queue-timeline]). Job sonunda kuyruklar geçiş sınırı olmadan şu sırayla boşaltılır: canlı log, results yüklemeleri, adım kayıtları ([:201-220][queue-drain]). Sonra canlı log socket'i kapatılır ([:225-226][queue-dispose]).
- Canlı log kuyruğu (kaynak): bir satır yalnız boş değilse ve kuyrukta 1024'ten az satır varsa kuyruğa girer. 1024 UTF-16 biriminden uzun bir satırın ilk 1024 birimi kalır ve sonuna `...` eklenir ([src/Runner.Common/JobServerQueue.cs:237-254][feed-enqueue], [:93][feed-limits]). Satırla birlikte adım log'undaki satır numarası da gider ([src/Runner.Worker/ExecutionContext.cs:1099-1120][feed-write]). Her geçiş 500'den çok satır alana kadar satır alır. Satırları her adımın ilk görüldüğü sırayla adıma göre gruplar ve her adımın satırlarını 100 satırlık mesajlarla gönderir. `startLine`, mesajın ilk satırının numarasıdır. İlk 240 geçişte her geçiş 250 ms bekler, sonra 500 ms bekler. Her mesajın 60 sn süresi vardır. Bir hata trace'e yazılır ve sıradaki mesaj yine gider. Boşaltma kuyruktaki her satırı alır, ama her adımın yalnız son iki mesajını gönderir ([:336-449][feed-queue], [:32-33][feed-delays], [:92][feed-limits]).
- Canlı log socket'i (kaynak, [src/Runner.Common/ResultsServer.cs:158-310][feed-socket]): upgrade isteği `Authorization: Bearer {token}` ve runner'ın `User-Agent` değerini taşır. Token, results çağrılarının token'ıdır. Runner bağlantıyı kuyruk başlarken başlatır: her biri en çok 30 sn süren en çok 3 deneme. İlk mesaj bu bağlantıyı bekler. Mesaj, `{value, stepId, startLine, count}` nesnesinin girintili JSON'udur (`StringUtil.ConvertToJson`). UTF-8 olarak, 1024 byte'lık fragment'lar halinde tek bir text mesajı olarak gönderilir. Başarısız bir fragment mesaj başına en çok 3 kez denenir. Her hatadan sonra runner yeni bir client oluşturur ve onun bağlantısını 100 ile 499 ms arası rastgele bir beklemeden sonra başlatır. Bu bağlantıyı beklemez. Teslim edilemeyen bir mesajdan sonra runner client'ını bırakır. Başlattığı bağlantılar beklemelerinden sonra yine çalışır. Client bulamayan bir bağlantı yeni bir client oluşturur. Sonraki mesaj son bağlantıyı bekler, bu yüzden açık bir socket bulabilir. Son başarısız bağlantıdan bu yana 10 dakika geçtiyse runner ayrıca hemen yeni bir bağlantı başlatır. Mesajın 60 sn'si yalnız gönderimleri kapsar. Sonda runner bir close frame'i gönderir ve onu beklemez.
- **Ölçüldü**, runner'ın kendi serializer'ı ile bir .NET container'ında ([tools/expr-probe](../tools/expr-probe/README.md)): 9 vakanın mesaj byte'ları ve fragment'ları. Vakalar arasında JSON kaçışları, boş satır, kesilen satır, sınırda kesilen surrogate çifti, büyük harfli step id ve iki fragment'a bölünen bir karakter vardır. Sınırda kesilen çift tek bir surrogate bırakır ve UTF-8 onu U+FFFD olarak yazar. Step id küçük harfle yazılır. Fixture'lar: [cases.jsonl](../tests/fixtures/feed/cases.jsonl), [frames.jsonl](../tests/fixtures/feed/frames.jsonl).
- OpenRunner sapmaları (runner davranışı değil):
  - Runner'ın yeniden denemesi, bağlantısını beklemediği bir client üzerinden gönderir. Bu yüzden yeniden deneme başarısız olur ([:241-268][feed-socket]). OpenRunner rastgele süreyi bekler, bağlanır ve bütün mesajı yeniden gönderir. Toplam 3 deneme yapılır. Teslim edilemeyen bir mesajdan sonra OpenRunner'ın socket'i ve bekleyen bir bağlantısı kalmaz.
  - Runner 10 dakika sonra hemen yeniden bağlanmayı yalnız bir bağlantı başarısız olduysa yapar. OpenRunner yalnız 10 dakika sonra yeniden bağlanır ve 10 dakikayı, başarısız gönderim dahil, kaybedilen her socket'ten sayar.
  - OpenRunner'ın 60 sn'si bütün mesajı kapsar: beklemeler, bağlantılar ve gönderimler.
  - OpenRunner `wss://` olmayan bir feed URL'sini reddeder, böylece token hiçbir zaman şifresiz gitmez. `ClientWebSocket` `ws://` de kabul eder.
  - Upgrade isteği, OpenRunner'ın her isteği gibi, OpenRunner'ın kendi `User-Agent` değerini taşır.
  - Runner socket'ini hiç okumaz. OpenRunner her gönderimden önce sunucunun gönderdiklerini okur: bir close, mesaj socket'e yazılmadan önce socket'i bitirir. Bir ping cevabını alır. 125 byte'tan büyük bir sunucu frame'i socket'i bitirir. Bu sınır RFC 6455 bölüm 5.5'teki control frame sınırıdır.
  - OpenRunner şu upgrade cevaplarını reddeder: durumu 101 olmayan, `Upgrade: websocket` taşımayan, `Connection` içinde `upgrade` token'ı taşımayan veya key'inin `Sec-WebSocket-Accept` değerini taşımayan cevap (RFC 6455 bölüm 4.1).
  - Close kesindir: ondan sonraki bir mesaj ne bağlanır ne gönderir.
  - OpenRunner bağlantıyı ilk geçişten önce, 60 sn'lik mesaj sınırının dışında bekler. Bu sırada satırlar kuyrukta bekler. Kuyrukta 1024 satır varken gelen satır atılır. Runner ise ilk geçişin satırlarını alır ve sonra bağlantıyı bekler.
- **Ölçülen** append blob yolu, adımı 111 karakterlik 30000 satır yazan kaydedilmiş bir job'da. Bu job'da `system.github.results_upload_with_sdk` değeri `true` idi, yani ölçülen yol SDK yoludur:
  - Oluşturma: gövdesiz `PUT {signed URL}`, `Content-Length: 0`, `x-ms-blob-type: AppendBlob`, `x-ms-blob-content-type: text/plain`, `If-None-Match: *` ve `Content-Type` yok. Cevap 201. Fixture: [official](../tests/fixtures/protocol/official/put-root-201-appendblob.json).
  - Ekleme: sorgusuna `comp=appendblock` eklenmiş signed URL, `Content-Type: application/octet-stream`, `x-ms-blob-*` header'ı yok. Gövde blok dosyasıdır, bu yüzden `Content-Length` dosyanın byte uzunluğudur. Cevap 201. Fixture: [official](../tests/fixtures/protocol/official/put-root-201-appendblock.json).
  - Mühürleme: sorgusuna `comp=seal` eklenmiş signed URL, gövde yok, `Content-Length: 0` ve `Content-Type` yok. Cevap 200. Fixture: [official](../tests/fixtures/protocol/official/put-root-200-seal.json).
  - Üç istek de block blob yüklemesindeki gibi `Accept`, `x-ms-version`, `x-ms-client-request-id` ve `x-ms-return-client-request-id` taşıdı.
  - 6 ekleme gövdesinin her biri byte order mark ile başladı. Bu yüzden mühürlenen blob her bloğun başında bir tane taşır.
  - Her biri 140 sayılan byte olan 14980 çıktı satırlık bir blok 2097200 byte'ta kapandı. Dosyası 2112183 byte idi: satırlar, satır sonları ve byte order mark'ın 3 byte'ı. Bu satırlardan 14979 tanesi 2 MiB'ın altında kalır, yani sayım satır sonunu dışarıda bırakır.
  - Metadata çağrısındaki `line_count`, log'un bütün bloklarının satır sayısıdır: adım için 30007 (14984, 14980 ve 43 satır), job için 30029 (14993, 14980 ve 56 satır).
  - Yüklemeler blokların kapandığı sırayla gitti: job log'u oluşturma ve ekleme, adım log'u oluşturma ve ekleme, job log'u ekleme, adım log'u ekleme, adım log'unun son eklemesi ve mühürlenmesi, `CreateStepLogsMetadata`. Ardından sonraki iki tek bloklu adım, metadata çağrılarıyla birlikte block blob olarak gitti. En son job log'unun son eklemesi ve mühürlenmesi, `CreateJobLogsMetadata`, `WorkflowStepsUpdate` ve completejob geldi.
  - Ekleme ve mühürleme URL'leri `comp` değerini signed sorgudan önce koyar. SDK signed sorguyu ayrı tutar ve kendi sorgusunun arkasına ekler ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:181-224][results-sas]).
  - **Canlıda doğrulandı**: OpenRunner, 30000 satırlık çok bloklu bir job'ı (`> 2 MiB` adım çıktısı) GitHub üzerinde AppendBlob create, append ve seal sırasıyla tamamladı.
- SDK append blob başarısı (kaynak, [Azure.Storage][az-storage] `AppendBlobRestClient.cs`): oluşturma ve ekleme yalnız 201 ile, mühürleme yalnız 200 ile başarılı olur. Her işlem kendi `x-ms-client-request-id` değerini ve kendi retry'larını taşır. Runner ekleme konumu vermez, bu yüzden retry edilen bir ekleme bir bloğu iki kez ekleyebilir.
- SDK olmadan **ölçülen** append blob yolu. Ölçüm, runner'ın kendi `ResultsHttpClient` sınıfı ile bir .NET container'ında yerel bir handler'a karşı yapıldı ([tools/expr-probe](../tools/expr-probe/README.md)). Fixture: [plain-upload.jsonl](../tests/fixtures/blob/plain-upload.jsonl).
  - Çok bloklu bir log'un ilk bloğu hiçbir şey göndermez. Oluşturma isteği kurulurken `FormatException: Cannot add value because header 'Content-Type' does not support multiple values.` hatası atılır. Bu, Azure blob'unda da belirtilmemiş blob türünde de olur. Runner log içerik türünü bir `StringContent("")` nesnesine ekler. Bu nesnede zaten `text/plain; charset=utf-8` vardır ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:325-351][results-plain-create]).
  - Sonraki bir blok, signed URL metninin arkasına `&comp=appendblock` ve son blokta ayrıca `&seal=true` eklenmiş adrese giden bir `PUT` isteğidir. Signed sorgudaki kaçışlar olduğu gibi kalır. Azure blob'unda istek `x-ms-blob-sealed: False`, son blokta `True` taşır. Belirtilmemiş blob türünde content header'ı yoktur. Hiçbir istek `Content-Type` taşımaz.
  - Tek bloklu bir log önceki gibi gider: `x-ms-blob-type: BlockBlob` yalnız Azure blob'unda, ve `Content-Type: text/plain`.
- OpenRunner sapması (runner davranışı değildir; runner'ın bunun yerine yaptığı [plain-upload.jsonl](../tests/fixtures/blob/plain-upload.jsonl) içinde ölçüldü): OpenRunner SDK olmadan runner'ın kurduğu oluşturma isteğini gönderir. Böylece çok bloklu bir log blob'a ulaşır. İstek gövdesiz bir `PUT {signed URL}` isteğidir. `Content-Length: 0` taşır. `Content-Type` log içerik türüdür, içerik türü yoksa `text/plain; charset=utf-8` olur. `x-ms-blob-type: AppendBlob` yalnız Azure blob'unda gider. Ekleme ve mühürleme ölçülen istekleri izler. OpenRunner `comp` değerini sorguya koyar. Signed URL'deki bir fragment hiçbir zaman gönderilmez.
- Kaydedilen basic job'ın **ölçülen** çağrı sırası, saniyeler acquirejob isteğinden itibaren:
  1. acquirejob (0.0), renewjob (1.1).
  2. Bağlantı kontrolleri `broker/health`, `run/health`, `token/ready` ve `broker/_ws/ping.sock` (2.0 ile 2.3 arası). `ingest.sock` 2.0'da açıldı.
  3. `WorkflowStepsUpdate` (2.5).
  4. 9 feed frame'inin hepsi 2.191 ile 2.194 arasında gönderildi.
  5. Log'u olan 9 adımın her biri için sırayla (3.2 ile 10.4 arası): `GetStepLogsSignedBlobURL`, blob `PUT`, `CreateStepLogsMetadata`. Bu adımlar "Set up job", çalışan 7 adım ve "Complete job". Atlanan adımın log'u yok. Step summary (`GetStepSummarySignedBlobURL`, `PUT`, `CreateStepSummaryMetadata`) dördüncü adım log'undan sonra geldi.
  6. `GetJobLogsSignedBlobURL`, `PUT`, `CreateJobLogsMetadata` (10.4 ile 11.0 arası).
  7. İkinci ve son `WorkflowStepsUpdate` (11.0). `ingest.sock` 11.3'te kapandı.
  8. completejob (11.6).

## 7. İptal

- **Ölçüldü**: iptal edilen iki job'ın her biri için broker, runner `Busy` ile beklerken dört `JobCancellation` mesajı gönderdi. Gövde `{jobId, timeout}` biçimindedir. Fixture: [official](../tests/fixtures/protocol/official/get-message-200-JobCancellation.json).
- **Ölçüldü**: çalışan adım iptal edildi, `if: cancelled()` koşullu adım çalıştı ve session geçerli kaldı.
- **Ölçüldü**: `timeout`, `d.hh:mm:ss.ffff` biçiminde bir .NET `TimeSpan` değeridir: gün, saat, dakika, saniye ve dört kesir hanesi. Ham kayıtta okundu; temizlenmiş [fixture](../tests/fixtures/protocol/official/get-message-200-JobCancellation.json) değeri değiştirir.
- **Kaynak**: runner `jobId` değerini çalışan job'ları arasında arar ve başka bir job için gelen iptali yok sayar ([src/Runner.Listener/JobDispatcher.cs:140-158][cancel-dispatch]). `timeout`, worker'ın durmak için aldığı süredir. Bu süre en az 60 saniye sayılır ve worker süre bitmeden 15 saniye önce öldürülür ([:1277-1285][cancel-kill]).
- OpenRunner sapmaları (runner davranışı değil):
  - Runner okuyamadığı bir gövdede (JSON değil, nesne değil, `null`, GUID metni olmayan bir `jobId`) exception atar ve durur. OpenRunner bir hata satırı yazar ve çalışan job devam eder.
  - Json.NET tekrarlanan bir üye adının son değerini tutar ([JsonSerializerInternalReader.cs:2344-2444][jsonnet-populate]). OpenRunner gövdeyi reddeder.
  - OpenRunner `timeout` değerini sabit .NET `TimeSpan` biçiminde okur ve `max(timeout, 60 sn) - 15 sn` uygular; eksik `timeout` değeri `0` sayılır, metin olmayan veya geçersiz değerler ise reddedilir ve çalışan job devam eder.

## 8. Kaydı silme

- Pipelines yolu (**ölçüldü**): `runner_event=remove` ile runner-registration (1.1), ardından `DELETE {tenant}/_apis/distributedtask/pools/0/agents/{id}`, cevap 204. Runner pool olarak `0` gönderir; sunucu pool değerini dikkate almaz ([src/Runner.Common/RunnerServer.cs:251-254][rs-delete-agent]). Fixture: [official](../tests/fixtures/protocol/official/delete-apis-distributedtask-pools-agents-204.json).
- Runner-admin yolu (**kaynak**): remove token ile `DELETE {entity}/runners/{id}` ([src/Runner.Common/RunnerDotcomServer.cs:106-110][dot-delete], [src/Runner.Listener/Configuration/ConfigurationManager.cs:558-563][cm-remove]). Fixture: [source](../tests/fixtures/protocol/source/delete-actions-runners.json).

## Kaydedilen öteki trafik

Resmi runner şu istekleri de yaptı. Bu doküman onları kullanmaz.

| İstek | Fixture |
| --- | --- |
| `GET https://api.github.com/_dns` | [official](../tests/fixtures/protocol/official/get-dns-200.json) |
| `GET https://api.github.com/zen` | [official](../tests/fixtures/protocol/official/get-zen-200.json) |
| `GET https://broker.actions.githubusercontent.com/health` | [official](../tests/fixtures/protocol/official/get-health-200.json) |
| `GET https://token.actions.githubusercontent.com/ready` | [official](../tests/fixtures/protocol/official/get-ready-204.json) |
| Action indirme: `api.github.com` adresinden `codeload.github.com` adresine 302 | [302](../tests/fixtures/protocol/official/get-root-302.json), [200](../tests/fixtures/protocol/official/get-root-200.json), [arşiv](../tests/fixtures/protocol/official/get-actions-200.json) |

[cm-tenant]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/ConfigurationManager.cs#L825-L886
[cred-auth]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/CredentialManager.cs#L80-L92
[cm-select]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/ConfigurationManager.cs#L152-L157
[cm-pat]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/ConfigurationManager.cs#L738-L823
[cred-token]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/CredentialManager.cs#L70-L77
[rsa]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/RSAFileKeyManager.cs#L21-L26
[cm-props]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/ConfigurationManager.cs#L426-L438
[cm-cred]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/ConfigurationManager.cs#L394-L420
[cm-pools]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/ConfigurationManager.cs#L218-L273
[cm-add]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/ConfigurationManager.cs#L338-L368
[cm-replace]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/ConfigurationManager.cs#L277-L337
[cm-update]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/ConfigurationManager.cs#L640-L674
[dot-auth]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/RunnerDotcomServer.cs#L121
[dot-entity]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/RunnerDotcomServer.cs#L179-L225
[dot-groups]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/RunnerDotcomServer.cs#L52-L57
[dot-byname]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/RunnerDotcomServer.cs#L45-L50
[dot-register]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/RunnerDotcomServer.cs#L69-L104
[cm-key]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/ConfigurationManager.cs#L202-L210
[runner-contract]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/DTWebApi/WebApi/Runner.cs#L6-L67
[cm-admin]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/ConfigurationManager.cs#L345-L363
[jit]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Runner.cs#L234-L256
[oauth-const]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/OAuth/VssOAuthConstants.cs#L23-L54
[jwt-life]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/OAuth/VssOAuthJwtBearerAssertion.cs#L137-L147
[signing]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/VssSigningCredentials.cs#L93-L188
[oauth-cred]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/OAuthCredential.cs#L25-L52
[oauth-http]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/OAuth/VssOAuthTokenHttpClient.cs#L86-L136
[bml-session-error]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/BrokerMessageListener.cs#L189-L210
[token-cache]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/Common/Common/Authentication/IssuedTokenProvider.cs#L215-L230
[raw-401]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/Common/Common/RawHttpMessageHandler.cs#L175-L214
[broker-session]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/BrokerHttpClient.cs#L139-L168
[broker-delete]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/BrokerHttpClient.cs#L191-L213
[broker-message]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/BrokerHttpClient.cs#L60-L137
[dispatch]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Runner.cs#L607-L821
[jobref]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/RunnerJobRequestRef.cs#L8-L18
[cancel]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/DTWebApi/WebApi/JobCancelMessage.cs#L11-L35
[refresh]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/DTWebApi/WebApi/RunnerRefreshMessage.cs#L12-L41
[refresh-config]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/DTWebApi/WebApi/RunnerRefreshConfigMessage.cs#L11-L52
[migration]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/MessageListener.cs#L264-L269
[force-refresh]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Runner.cs#L791-L795
[shutdown]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/DTPipelines/Pipelines/RunnerShutdownMessage.cs#L9-L35
[msgutil]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/Util/MessageUtil.cs#L8-L11
[ack-call]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Runner.cs#L690-L712
[broker-ack]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/BrokerHttpClient.cs#L215-L283
[broker-error]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/RSWebApi/Contracts/BrokerError.cs
[broker-kinds]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/RSWebApi/Contracts/BrokerErrorKind.cs
[broker-errors]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/BrokerHttpClient.cs#L116-L134
[broker-parse]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/BrokerHttpClient.cs#L285-L304
[broker-ack-errors]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/BrokerHttpClient.cs#L271-L280
[bml-session-new]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/BrokerMessageListener.cs#L107-L110
[bml-delete]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/BrokerMessageListener.cs#L252
[bml-ack]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/BrokerMessageListener.cs#L435
[raw-read]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/RawHttpClientBase.cs#L261-L288
[retry-request]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/RunnerService.cs#L85-L110
[broker-retry]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/BrokerServer.cs#L223-L231
[broker-ack-server]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/BrokerServer.cs#L84-L90
[rs-delete-agent]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/RunnerServer.cs#L251-L254
[rs-acquire]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/RSWebApi/RunServiceHttpClient.cs#L70-L121
[rs-renew]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/RSWebApi/RunServiceHttpClient.cs#L184-L229
[rs-complete]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/RSWebApi/RunServiceHttpClient.cs#L123-L182
[renew-loop]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/JobDispatcher.cs#L748-L852
[renew-first]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/JobDispatcher.cs#L380-L414
[renew-errors]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/JobDispatcher.cs#L769-L848
[renew-null]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/JobDispatcher.cs#L748-L810
[abandon]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/JobDispatcher.cs#L612-L615
[abandon-line]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/JobDispatcher.cs#L700-L702
[rs-no-complete]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/JobDispatcher.cs#L1124-L1128
[cancel-first]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/JobDispatcher.cs#L401-L417
[cancel-dispatch]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/JobDispatcher.cs#L140-L158
[cancel-kill]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/JobDispatcher.cs#L1277-L1285
[jsonnet-populate]: https://github.com/JamesNK/Newtonsoft.Json/blob/0a2e291c0d9c0c7675d445703e51750363a549ef/Src/Newtonsoft.Json/Serialization/JsonSerializerInternalReader.cs#L2344-L2444
[job-connection]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/JobDispatcher.cs#L1244-L1250
[rs-error]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/RSWebApi/RunServiceHttpClient.cs#L237-L258
[run-server]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/RunServer.cs#L63-L102
[force-fail]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/JobDispatcher.cs#L1208-L1226
[results-paths]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/ResultsHttpClient.cs#L615-L623
[feed]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/JobServerQueue.cs#L132
[results-token]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/JobServerQueue.cs#L121-L138
[queue-start]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Worker/JobRunner.cs#L85
[queue-results]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/JobServerQueue.cs#L522-L610
[queue-delete]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/JobServerQueue.cs#L979-L1007
[queue-timeline]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/JobServerQueue.cs#L627-L720
[queue-merge]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/JobServerQueue.cs#L779-L882
[queue-delays]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/JobServerQueue.cs#L33-L35
[queue-drain]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/JobServerQueue.cs#L201-L220
[queue-dispose]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/JobServerQueue.cs#L225-L226
[feed-delays]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/JobServerQueue.cs#L32-L33
[feed-write]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Worker/ExecutionContext.cs#L1099-L1120
[feed-enqueue]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/JobServerQueue.cs#L237-L254
[feed-limits]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/JobServerQueue.cs#L92-L93
[feed-queue]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/JobServerQueue.cs#L336-L449
[feed-socket]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/ResultsServer.cs#L158-L310
[results-time]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/ResultsHttpClient.cs#L613
[results-limit]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/ResultsHttpClient.cs#L396-L412
[results-sdk]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/ResultsHttpClient.cs#L226-L289
[results-sdk-options]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/ResultsHttpClient.cs#L198-L205
[results-sdk-constants]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/ResultsHttpClient.cs#L626-L627
[az-core]: https://github.com/Azure/azure-sdk-for-net/tree/84e76f0ebc1bb8ce92b5c28b2eddfa6016cfdc4a/sdk/core/Azure.Core/src/Pipeline
[az-storage]: https://github.com/Azure/azure-sdk-for-net/tree/ee03a772f5ed0c3561ce7e66cbf9855a8ffbd98a/sdk/storage
[feed-line]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Worker/ExecutionContext.cs#L1105
[dot-delete]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/RunnerDotcomServer.cs#L106-L110
[cm-remove]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/ConfigurationManager.cs#L558-L563
[config-updater]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/RunnerConfigUpdater.cs
[refresh-server]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/RunnerServer.cs#L321-L332
[refresh-call]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/DTGenerated/Generated/TaskAgentHttpClientBase.cs#L840-L860
[vss-read]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/VssHttpClientBase.cs#L756-L793
[updates-call]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/DTGenerated/Generated/TaskAgentHttpClientBase.cs#L805-L829
[vss-negotiate]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/VssHttpClientBase.cs#L970-L995
[am-start]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Runner.cs#L318-L325
[am-state]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/HostContext.cs#L225-L287
[am-migrated]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Configuration/CredentialManager.cs#L53-L58
[am-creds]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/BrokerMessageListener.cs#L94-L124
[am-acquire]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Runner.cs#L726-L731
[am-reload]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/BrokerMessageListener.cs#L146-L153
[am-errors]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/BrokerMessageListener.cs#L189-L236
[am-acquire-error]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Runner.cs#L745-L757
[am-telemetry]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Runner.cs#L924-L946
[am-claims]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Listener/Runner.cs#L948-L1062
[step-condition]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Worker/StepsRunner.cs#L217-L228
[log-line]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/Logging.cs#L86
[log-block]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Common/Logging.cs#L73-L166
[results-append]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/ResultsHttpClient.cs#L291-L395
[results-log-file]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/ResultsHttpClient.cs#L424-L501
[results-sas]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/ResultsHttpClient.cs#L181-L224
[results-plain-create]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/ResultsHttpClient.cs#L325-L351
[complete-steps]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Worker/ExecutionContext.cs#L565-L596
[complete-annotations]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Worker/ExecutionContext.cs#L598-L615
[complete-body]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Worker/JobRunner.cs#L318-L333
[complete-outputs]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Worker/JobExtension.cs#L803-L830
[hooks-ext]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Worker/JobExtension.cs#L304-L332
[hooks-post]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Worker/JobExtension.cs#L573-L582
[hooks-provider]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Worker/JobHookProvider.cs#L38-L93
[results-diag-url]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/ResultsHttpClient.cs#L85-L96
[results-diag-upload]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Sdk/WebApi/WebApi/ResultsHttpClient.cs#L503-L513
[container-ops-linux]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Worker/ContainerOperationProvider.cs#L51
[container-action-linux]: https://github.com/actions/runner/blob/d1eb12d4b115c301201de27d667284e1a80f2ab5/src/Runner.Worker/Handlers/ContainerActionHandler.cs#L36
