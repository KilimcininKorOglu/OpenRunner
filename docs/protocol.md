# Runner protocol

[Türkçe](protocol.tr.md)

This document describes the HTTP protocol between a self-hosted runner and github.com, in the order a runner uses it. OpenRunner implements the runner side of this protocol.

## Sources

Every statement has one of two labels:

- **Measured**: seen in recorded traffic. The scrubbed exchanges are in [`tests/fixtures/protocol/official/`](../tests/fixtures/protocol/official/) (the official runner behind a proxy) and [`tests/fixtures/protocol/github-act-runner/`](../tests/fixtures/protocol/github-act-runner/). Secrets, names and ids in these files are fake values.
- **Source**: read in the source code of the official runner and not seen in the recorded traffic. Exchanges in [`tests/fixtures/protocol/source/`](../tests/fixtures/protocol/source/) are written by hand from the source and carry `"measured": false`.

Source links point to these commits:

- actions/runner: `d1eb12d4b115c301201de27d667284e1a80f2ab5`
- github-act-runner: `c934667526f602e5732e7072fcd53b36cf044e37`

The tables link the official runner's exchanges. When github-act-runner made the same call, its exchange has the same file name in its own directory.

Counts in this document (for example, how many messages arrived) come from the private recordings. The fixtures keep one exchange per request type and status.

## Hosts

| Host | Use |
| --- | --- |
| `api.github.com` | runner-registration, runner-admin registration, registration tokens |
| `pipelines*.actions.githubusercontent.com` | pipelines registration path (tenant URL from runner-registration) |
| `tokenghub.actions.githubusercontent.com` | OAuth access tokens |
| `broker.actions.githubusercontent.com` | broker session and messages |
| `run-actions-{n}-azure-{region}.actions.githubusercontent.com` | run service: acquire, renew and complete jobs |
| `results-receiver.actions.githubusercontent.com` | step and job logs, step status, live log |
| `*.blob.core.windows.net` | log upload through signed URLs |
| `launch.actions.githubusercontent.com` | action resolution |

## 1. Registration

### 1.1 runner-registration

The runner exchanges the registration token for a tenant URL and a token.

- Request: `POST https://api.github.com/actions/runner-registration` with `Authorization: RemoteAuth <registration token>` and the JSON body `{url, runner_event}`. `runner_event` is `register` or `remove`. Source: [src/Runner.Listener/Configuration/ConfigurationManager.cs:825-886][cm-tenant].
- Response: `{url, token_schema, token, use_v2_flow}`. The source maps `use_v2_flow` to `UseRunnerAdminFlow` ([src/Runner.Listener/Configuration/CredentialManager.cs:80-92][cred-auth]).
- **Measured**: the response had `url`, `token_schema` (`OAuthAccessToken`) and `token`, and no `use_v2_flow`. Both clients therefore used the pipelines path. Fixtures: [official](../tests/fixtures/protocol/official/post-actions-runner-registration-200.json), [github-act-runner](../tests/fixtures/protocol/github-act-runner/post-actions-runner-registration-200.json).
- The value of `use_v2_flow` selects the path: false or missing selects the pipelines path (1.2), true selects the runner-admin path (1.3). Source: [src/Runner.Listener/Configuration/ConfigurationManager.cs:152-157][cm-select].

A registration token can come from a personal access token: `POST https://api.github.com/{repos/{owner}/{repo}|orgs/{org}|enterprises/{enterprise}}/actions/runners/registration-token` with HTTP basic auth (user `github`). The remove flow uses `remove-token`. **Source**: [src/Runner.Listener/Configuration/ConfigurationManager.cs:738-823][cm-pat], response `{token, expires_at}` ([src/Runner.Listener/Configuration/CredentialManager.cs:70-77][cred-token]). Fixture: [source/post-repos-actions-runners-registration-token.json](../tests/fixtures/protocol/source/post-repos-actions-runners-registration-token.json).

### 1.2 Pipelines path (measured)

All calls go to the tenant URL from 1.1 with `Authorization: Bearer <token from 1.1>`.

| Step | Request | Response | Fixture |
| --- | --- | --- | --- |
| Connection check | `GET {tenant}/_apis/connectionData?connectOptions&lastChangeId&lastChangeId64` | 200, `{deploymentId, deploymentType, instanceId, locationServiceData}` | [official](../tests/fixtures/protocol/official/get-apis-connectionData-200.json) |
| Runner groups | `GET {tenant}/_apis/distributedtask/pools?poolType=Automation` | 200, `{count, value}` | [official](../tests/fixtures/protocol/official/get-apis-distributedtask-pools-200.json) |
| Existing runner (pool `0` searches every pool) | `GET {tenant}/_apis/distributedtask/pools/0/agents?agentName&includeCapabilities` | 200, `{count, value}` | [official](../tests/fixtures/protocol/official/get-apis-distributedtask-pools-agents-200.json) |
| Add runner | `POST {tenant}/_apis/distributedtask/pools/{pool}/agents` | 200, the agent | [official](../tests/fixtures/protocol/official/post-apis-distributedtask-pools-agents-200.json) |
| Existing runner found (`--replace`) | `GET {tenant}/_apis/distributedtask/pools/0/agents?agentName&includeCapabilities` | 200, `{count: 1, value: [agent]}` | [official](../tests/fixtures/protocol/official/get-apis-distributedtask-pools-agents-200-existing.json) |
| Replace runner (`--replace`) | `PUT {tenant}/_apis/distributedtask/pools/{pool}/agents/{id}` | 200, the agent | [official](../tests/fixtures/protocol/official/put-apis-distributedtask-pools-agents-200.json) |

- Add runner request body: `labels, maxParallelism, createdOn, authorization.publicKey{exponent, modulus}, id, name, version, osDescription, ephemeral, disableUpdate, status, provisioningState`.
- Replace (**measured**): when the search finds a runner with the same name and `--replace` is given, the runner sends `PUT` with the found agent. It keeps `id`, `name`, `createdOn`, `enabled`, `status` and `provisioningState` from the server, and sets new `labels`, `maxParallelism` 1, `authorization.publicKey` (the new key only; `clientId` is dropped), `version`, `osDescription`, `ephemeral` and `disableUpdate`. Fields of the server answer that the agent type does not hold (`queueName`, `runnerGroupId`, `currentParallelism`, `isVirtual`, `isElastic`, `owningTenant`, `runnerGroupName`) are not sent. Without `--replace`, an unattended configuration fails ([src/Runner.Listener/Configuration/ConfigurationManager.cs:277-337][cm-replace], [src/Runner.Listener/Configuration/ConfigurationManager.cs:640-674][cm-update]).
- The runner creates a 2048-bit RSA key before registration ([src/Runner.Listener/Configuration/RSAFileKeyManager.cs:21-26][rsa]). The public part is sent in `authorization.publicKey`.
- The response carries `authorization{authorizationUrl, clientId, publicKey}` and `properties`. **Measured** properties: `ServerUrl`, `ServerUrlV2`, `UseV2Flow` (true) and `RequireFipsCryptography` (true).
- `ServerUrlV2` and `UseV2Flow` in `properties` turn on the broker for a runner registered through this path ([src/Runner.Listener/Configuration/ConfigurationManager.cs:426-438][cm-props]). `clientId`, `authorizationUrl` and `RequireFipsCryptography` become the OAuth credential ([src/Runner.Listener/Configuration/ConfigurationManager.cs:394-420][cm-cred]).
- Source for the calls: [src/Runner.Listener/Configuration/ConfigurationManager.cs:218-273][cm-pools] and [src/Runner.Listener/Configuration/ConfigurationManager.cs:338-368][cm-add].

### 1.3 Runner-admin path (source)

All calls go to `api.github.com` with `Authorization: RemoteAuth <registration token>` ([src/Runner.Common/RunnerDotcomServer.cs:121][dot-auth]). The entity URL is `repos/{owner}/{repo}/actions`, `orgs/{org}/actions` or `enterprises/{enterprise}/actions` ([src/Runner.Common/RunnerDotcomServer.cs:179-225][dot-entity]).

| Step | Request | Source | Fixture |
| --- | --- | --- | --- |
| Runner groups | `GET {entity}/runner-groups`, response `{total_count, runner_groups[{id, name, default, is_hosted}]}` | [src/Runner.Common/RunnerDotcomServer.cs:52-57][dot-groups] | [source](../tests/fixtures/protocol/source/get-actions-runner-groups.json) |
| Existing runner | `GET {entity}/runners?name={name}`, response `{total_count, runners}` | [src/Runner.Common/RunnerDotcomServer.cs:45-50][dot-byname] | [source](../tests/fixtures/protocol/source/get-actions-runners-by-name.json) |
| Add runner | `POST https://api.github.com/actions/runners/register`, body `{url, group_id, name, version, updates_disabled, ephemeral, labels, public_key}`; with `--replace` also `runner_id` and `replace` | [src/Runner.Common/RunnerDotcomServer.cs:69-104][dot-register] | [source](../tests/fixtures/protocol/source/post-actions-runners-register.json) |

- `public_key` is the .NET RSA XML form of the public key ([src/Runner.Listener/Configuration/ConfigurationManager.cs:202-210][cm-key]).
- The response is `{id, name, authorization{authorization_url, legacy_authorization_url, server_url, client_id}}` ([src/Sdk/DTWebApi/WebApi/Runner.cs:6-67][runner-contract]). The runner stores `server_url` as `ServerUrlV2` and turns on the broker ([src/Runner.Listener/Configuration/ConfigurationManager.cs:345-363][cm-admin]).

### 1.4 JIT configuration (source)

`--jitconfig` takes base64 of a JSON object. Each key is a file name and each value is the base64 file content. The runner decodes the object and writes each file ([src/Runner.Listener/Runner.cs:234-256][jit]). The files are `.runner`, `.credentials` and `.credentials_rsaparams`. Measured: in a generate-jitconfig response every `.runner` value is a JSON string (`"AgentId": "<digits>"`, `"Ephemeral": "True"`, `"UseV2Flow": "true"`) and `PoolName` is null; Json.NET converts the text to the number and bool properties of `RunnerSettings`. Fixture with synthetic values: [source/jitconfig.json](../tests/fixtures/protocol/source/jitconfig.json).

## 2. Access token

The runner gets a short-lived access token with the OAuth client credentials grant and a signed JWT.

- Request: `POST {authorizationUrl}` with the form fields `grant_type=client_credentials`, `client_assertion_type=urn:ietf:params:oauth:client-assertion-type:jwt-bearer` and `client_assertion=<JWT>`. Field names: [src/Sdk/WebApi/WebApi/OAuth/VssOAuthConstants.cs:23-54][oauth-const].
- **Measured** URL: `https://tokenghub.actions.githubusercontent.com/_apis/oauth2/token/{id}`.
- JWT: **measured** header `{alg, typ}` and claims `aud, exp, iss, jti, nbf, sub`. The token lives five minutes ([src/Sdk/WebApi/WebApi/OAuth/VssOAuthJwtBearerAssertion.cs:137-147][jwt-life]).
- Algorithm: the source signs with PS256 when `RequireFipsCryptography` is true and with RS256 otherwise ([src/Sdk/WebApi/WebApi/VssSigningCredentials.cs:93-188][signing]). **Measured**: `RequireFipsCryptography` was true and the JWT used PS256.
- Response: `{access_token, expires_in, token_type}`. Fixture: [official](../tests/fixtures/protocol/official/post-apis-oauth2-token-200.json).
- The request goes to `oauthEndpointUrl` of `.credentials` when the file has it, and to `authorizationUrl` otherwise. The JWT audience is always `authorizationUrl` ([src/Runner.Listener/Configuration/OAuthCredential.cs:25-52][oauth-cred]).
- Error (**source**): a 400 with a JSON body is read like a 200. A body with `{error, error_description}` and no `access_token` is an OAuth error. `invalid_client` means the registration was deleted from the server; an `error_description` with "Current server time is" means the local clock is off ([src/Sdk/WebApi/WebApi/OAuth/VssOAuthTokenHttpClient.cs:86-102][oauth-http], [src/Runner.Listener/BrokerMessageListener.cs:189-210][bml-session-error]). Fixture: [source](../tests/fixtures/protocol/source/post-apis-oauth2-token-400.json). Any other status is not a token answer.
- Retries (**source**): six attempts for 429, 500, 502, 503, 504 and transient network errors, with the exponential VSS wait ([src/Sdk/WebApi/WebApi/OAuth/VssOAuthTokenHttpClient.cs:104-136][oauth-http]).
- Refresh (**source**): the runner keeps the token and does not look at `expires_in`. It gets a new token when it reconnects (each session attempt, each retried poll, a `ForceTokenRefresh` message) and after a 401: the request is sent once more with a new token, and a second 401 ends it ([src/Sdk/Common/Common/Authentication/IssuedTokenProvider.cs:215-230][token-cache], [src/Sdk/Common/Common/RawHttpMessageHandler.cs:175-214][raw-401]).

## 3. Broker session

All broker calls use `Authorization: Bearer <access token>` and the base URL `ServerUrlV2`.

- Create: `POST {broker}/session`, body `{sessionId, ownerName, agent{id, name, version, osDescription, ephemeral, status, provisioningState}, useFipsEncryption, brokerSession}`. **Measured** response 201 `{sessionId, ownerName, assignmentQueued, brokerSession}`. Source: [src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:139-168][broker-session]. Fixture: [official](../tests/fixtures/protocol/official/post-session-201.json). **Measured** error: 401 without a body ([github-act-runner](../tests/fixtures/protocol/github-act-runner/post-session-401.json)).
- A new session sends `sessionId` as `Guid.Empty` (`00000000-0000-0000-0000-000000000000`), because the runner never sets it ([src/Runner.Listener/BrokerMessageListener.cs:107-110][bml-session-new]). **Measured** in the same fixture.
- Create errors (**source**): 403 is access denied and 409 is a session conflict. Any other failure is a plain error ([src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:139-168][broker-session]).
- Delete: `DELETE {broker}/session?sessionId={id}`, **measured** 204. Source: [src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:191-213][broker-delete]. Fixture: [official](../tests/fixtures/protocol/official/delete-session-204.json). The runner gives up after 30 seconds ([src/Runner.Listener/BrokerMessageListener.cs:252][bml-delete]).
- **Measured**: the official runner opened the websocket `wss://broker.actions.githubusercontent.com/_ws/ping.sock` (101) and no frames were sent. Fixture: [official](../tests/fixtures/protocol/official/get-ws-ping-sock-101.json).

## 4. Messages

### 4.1 Poll

`GET {broker}/message?sessionId&status&runnerVersion&os&architecture&disableUpdate` is a long poll ([src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:60-137][broker-message]).

- `status` is `Online` while the runner is idle and `Busy` while it runs a job. **Measured** with the official runner: 14 polls with `Online` (11 returned a job request, 2 returned 202, 1 had no response) and 20 polls with `Busy` (8 returned a cancellation, 1 returned 202, 11 had no response).
- **Measured** (github.com, OpenRunner, a probe build that polled with `Busy` from its first poll on): an idle runner got no job; the job stayed queued for 160 seconds. The first poll with `Online` got it.
- **Measured** (github.com, OpenRunner at commit 1a8db64 with a shared limit of one job over three registrations in one process, a test build that held each job for 150 s; the limit is removed since): the idle registrations polled with `Online` first and with `Busy` once the limit was reached. The broker still gave them jobs on `Busy` polls. In a first run, two of two jobs came on the first `Busy` poll. In a second run, one job came on a `Busy` poll after the `Busy` poll of every registration had returned 202. GitHub showed each job as started when it was acquired, so time between the acquire and the start of the work counts as job time.
- **Measured** (github.com, OpenRunner at commit 9f40d2d with three registrations on three repositories in one process, a test build that held each job for 150 s): three jobs started on the three repositories at once went to the three registrations within 5 s and ran at the same time. A second job on the first repository, started about 50 s later while that registration ran its job and polled with `Busy`, stayed queued for about 2 minutes; the `Busy` polls of that registration got no message. The job came to the same registration on an `Online` poll 0.7 s after the first job was completed. The first job was not cancelled.
- OpenRunner deviation (not runner behaviour): one process serves several registrations. Each registration runs one job at a time and reports `Busy` while it does, as one runner process does; there is no limit over all registrations. A poll in flight is sent again when the job of its registration starts or ends.
- 200: an envelope `{messageId, messageType, body}`. `body` is a JSON string. Fixture: [official](../tests/fixtures/protocol/official/get-message-200-RunnerJobRequest.json).
- 202: no message; the runner polls again. Fixture: [official](../tests/fixtures/protocol/official/get-message-202.json).
- A poll can end without a response when the connection closes. Fixture: [official](../tests/fixtures/protocol/official/get-message-none.json).
- **Measured**: message bodies were plain JSON, not encrypted.
- Body (**source**): a success without an `application/json` body is no message. A JSON body that does not parse is no message either, because the runner ignores the parser error. A member of the wrong type is an error. A missing or null member keeps its default value ([src/Sdk/WebApi/WebApi/RawHttpClientBase.cs:261-288][raw-read]).
- Retries (**source**): the runner sends a poll up to five times and waits 5 to 15 seconds between attempts. It does not retry a 401, an access denial, `RunnerNotFound`, `HostedRunnerDeprovisioned` or `RunnerSessionInvalid` ([src/Runner.Common/RunnerService.cs:85-110][retry-request], [src/Runner.Common/BrokerServer.cs:223-231][broker-retry]).

### 4.2 Message types

The runner dispatches on `messageType` ([src/Runner.Listener/Runner.cs:607-821][dispatch]).

| `messageType` | Body | Label | Fixture |
| --- | --- | --- | --- |
| `RunnerJobRequest` | `{billing_owner_id, run_service_url, runner_request_id, should_acknowledge}` ([src/Runner.Listener/RunnerJobRequestRef.cs:8-18][jobref]) | Measured | [official](../tests/fixtures/protocol/official/get-message-200-RunnerJobRequest.json), [github-act-runner](../tests/fixtures/protocol/github-act-runner/get-message-200-RunnerJobRequest.json) |
| `JobCancellation` | `{jobId, timeout}` ([src/Sdk/DTWebApi/WebApi/JobCancelMessage.cs:11-35][cancel]) | Measured | [official](../tests/fixtures/protocol/official/get-message-200-JobCancellation.json) |
| `RunnerRefresh` | `{target_version, download_url, sha256_checksum, os}` ([src/Sdk/DTWebApi/WebApi/RunnerRefreshMessage.cs:12-41][refresh]) | Source | [source](../tests/fixtures/protocol/source/get-message-200-RunnerRefresh.json) |
| `RunnerRefreshConfig` | `{runnerQualifiedId, configType, serviceType, configRefreshURL}` ([src/Sdk/DTWebApi/WebApi/RunnerRefreshConfigMessage.cs:11-52][refresh-config]) | Source | [source](../tests/fixtures/protocol/source/get-message-200-RunnerRefreshConfig.json) |
| `BrokerMigration` | `{brokerBaseUrl}` ([src/Runner.Listener/MessageListener.cs:264-269][migration]) | Source | [source](../tests/fixtures/protocol/source/get-message-200-BrokerMigration.json) |
| `ForceTokenRefresh` | not read ([src/Runner.Listener/Runner.cs:791-795][force-refresh]) | Source | [source](../tests/fixtures/protocol/source/get-message-200-ForceTokenRefresh.json) |
| `RunnerShutdown` | `{reason}` ([src/Sdk/DTPipelines/Pipelines/RunnerShutdownMessage.cs:9-35][shutdown]) | Source | [source](../tests/fixtures/protocol/source/get-message-200-RunnerShutdown.json) |

`RunnerJobRequest` is the job request of the run service ([src/Runner.Common/Util/MessageUtil.cs:8-11][msgutil]).

### 4.3 Acknowledge

When `should_acknowledge` is true, the runner acknowledges the job request before it acquires the job ([src/Runner.Listener/Runner.cs:690-712][ack-call]).

- Request: `POST {broker}/acknowledge?sessionId&status&runnerVersion&os&architecture`, body `{runnerRequestId}`. Source: [src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:215-283][broker-ack].
- **Measured**: every job request had `should_acknowledge` true, and every acknowledge returned 200. Fixture: [official](../tests/fixtures/protocol/official/post-acknowledge-200.json).
- **Source**: the runner does not retry an acknowledge and gives up after five seconds ([src/Runner.Common/BrokerServer.cs:84-90][broker-ack-server], [src/Runner.Listener/BrokerMessageListener.cs:435][bml-ack]).

### 4.4 Broker errors

A failed poll or acknowledge can carry `{source, errorKind, statusCode, errorMessage}` ([src/Sdk/RSWebApi/Contracts/BrokerError.cs][broker-error], kinds in [src/Sdk/RSWebApi/Contracts/BrokerErrorKind.cs][broker-kinds]). The runner reads `errorKind` only when `source` is `actions-broker-listener` ([src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:285-304][broker-parse]). A poll reads `RunnerNotFound`, `RunnerVersionTooOld`, `HostedRunnerDeprovisioned` and `RunnerSessionInvalid` ([src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:116-134][broker-errors]). An acknowledge reads `AcknowledgeJobNotFound` and `RunnerNotFound` ([src/Sdk/WebApi/WebApi/BrokerHttpClient.cs:271-280][broker-ack-errors]). Any other error body is a plain failure. A 401 never reaches this step, because the message handler ends the request first ([src/Sdk/Common/Common/RawHttpMessageHandler.cs:175-214][raw-401]).

| `errorKind` | Runner action | Label | Fixture |
| --- | --- | --- | --- |
| `RunnerSessionInvalid` | session expired; create a new session | Measured, status 400 | [github-act-runner](../tests/fixtures/protocol/github-act-runner/get-message-400-RunnerSessionInvalid.json) |
| `RunnerNotFound` | the registration is gone | Source | [source](../tests/fixtures/protocol/source/get-message-error-RunnerNotFound.json) |
| `RunnerVersionTooOld` | access denied; the reported `runnerVersion` is too old | Source | [source](../tests/fixtures/protocol/source/get-message-error-RunnerVersionTooOld.json) |
| `HostedRunnerDeprovisioned` | GitHub-hosted runners only | Source | [source](../tests/fixtures/protocol/source/get-message-error-HostedRunnerDeprovisioned.json) |
| `AcknowledgeJobNotFound` | acknowledge only; the job request is gone | Source | [source](../tests/fixtures/protocol/source/post-acknowledge-error-AcknowledgeJobNotFound.json) |

**Measured**: a poll with an expired token returned 401 without a body ([github-act-runner](../tests/fixtures/protocol/github-act-runner/get-message-401.json)).

### 4.5 Config refresh (source)

A `RunnerRefreshConfig` message makes the runner exchange `.runner` or `.credentials` for a new version ([src/Runner.Listener/RunnerConfigUpdater.cs][config-updater]). Both calls go to the pipelines server (`ServerUrl`) with the token of the registration ([src/Runner.Common/RunnerServer.cs:321-332][refresh-server]). The runner never requests `configRefreshURL`. The routes come from the recorded location data.

| Step | Request | Response | Fixture |
| --- | --- | --- | --- |
| Refresh | `POST {tenant}/_apis/distributedtask/agents/{agentId}/runnerconfigrefresh/{runner\|credentials}`, body: the base64 of the current file as a JSON string ([src/Sdk/DTGenerated/Generated/TaskAgentHttpClientBase.cs:840-860][refresh-call]) | `{count, value}`, `value` the base64 of the new file; the SDK reads a string answer as a collection ([src/Sdk/WebApi/WebApi/VssHttpClientBase.cs:756-793][vss-read]) | [source](../tests/fixtures/protocol/source/post-apis-distributedtask-agents-runnerconfigrefresh-200.json) |
| No change | the same request | an empty `value`; a null or missing `value` or an answer without content means the same | [source](../tests/fixtures/protocol/source/post-apis-distributedtask-agents-runnerconfigrefresh-200-unchanged.json) |
| Telemetry | `PUT {tenant}/_apis/distributedtask/pools/{poolId}/agents/{agentId}/updates?currentState=RefreshConfig&updateTrace={text}`, no body; the query values are escaped like `Uri.EscapeDataString` ([src/Sdk/DTGenerated/Generated/TaskAgentHttpClientBase.cs:805-829][updates-call]) | the runner (`TaskAgent`) | [source](../tests/fixtures/protocol/source/put-apis-distributedtask-pools-agents-updates-200.json) |

Both calls ask for a preview API version, because neither location has a released version ([src/Sdk/WebApi/WebApi/VssHttpClientBase.cs:970-995][vss-negotiate]); the fixtures carry the exact headers. An answer with content must be `application/json`.

**Measured** (github.com, OpenRunner on a repository runner, both calls sent without a `RunnerRefreshConfig` message): the update-state call returned a success. The refresh call returned 200 with `application/json; charset=utf-8` and the `{count, value}` wrapper, `count` the length of `value`. For both `runner` and `credentials`, `value` was the base64 of the file that was sent, byte for byte; the credentials had no `authorizationUrlV2`.

### 4.6 Auth migration (source)

The runner can take its broker tokens from a second token URL, `authorizationUrlV2` in `.credentials`. No recorded traffic carries this key or `EnableAuthMigrationByDefault`, so this section is source only.

- State: the migration starts off. It is allowed from the start when the OAuth `.credentials` has the key `EnableAuthMigrationByDefault`; only the key is read, not its value ([src/Runner.Listener/Runner.cs:318-325][am-start]). A config refresh of `.credentials` allows it when the new file has `authorizationUrlV2` and defers it for 365 days otherwise ([src/Runner.Listener/RunnerConfigUpdater.cs][config-updater]).
- Deferral: a deferral turns the migration off until its time has passed. After the first allow, a timer checks every 60 seconds and allows the migration again once the deferral time has passed ([src/Runner.Common/HostContext.cs:225-287][am-state]).
- Credentials: with the migration allowed and a non-empty `authorizationUrlV2`, that URL replaces `authorizationUrl`: it becomes the JWT audience and, without `oauthEndpointUrl`, the token URL ([src/Runner.Listener/Configuration/OAuthCredential.cs:25-52][oauth-cred]). A `.credentials_migrated` with the OAuth scheme replaces `.credentials` for this ([src/Runner.Listener/Configuration/CredentialManager.cs:53-58][am-migrated]).
- Who uses which: the broker session and polls, and the job acquire, use the V2 credentials; the pipelines server keeps the V1 credentials ([src/Runner.Listener/BrokerMessageListener.cs:94-124][am-creds], [src/Runner.Listener/Runner.cs:726-731][am-acquire]). The broker reloads the V2 credentials before the next poll after each change of the state, once its first session is open ([src/Runner.Listener/BrokerMessageListener.cs:146-153, 290-298, 545-551][am-reload]).
- Failures with the migration allowed: a failed session or poll is retried and defers the migration for 60 minutes, and the stop rules for 401, access denial, `RunnerNotFound` and `invalid_client` do not apply. `HostedRunnerDeprovisioned` still stops the runner. A failed acquire other than 404, 409 or 422 defers it too ([src/Runner.Listener/BrokerMessageListener.cs:189-236, 329-393][am-errors], [src/Runner.Listener/Runner.cs:745-757][am-acquire-error]).
- Telemetry: each change is queued as `"{UTC time, format O}: {trace}"`. From 60 seconds after the first change, the queue is sent one entry at a time, 10 seconds apart, with the telemetry call of 4.5; a failed entry goes back to the end of the queue ([src/Runner.Listener/Runner.cs:924-946, 1064-1114][am-telemetry]).
- Claims check: every 100 minutes after the first change, with the migration allowed and two different token URLs, the runner gets a token from each URL and compares the JWT claims `owner_id`, `runner_id`, `runner_group_id`, `scale_set_id`, `is_ephemeral` and `labels`, names without regard to case. A claim that the V1 token has with a value and the V2 token does not have with the same value defers the migration for 60 minutes ([src/Runner.Listener/Runner.cs:948-1062][am-claims]).

## 5. Job

The runner acquires the job at `run_service_url` from the job request, with `Authorization: Bearer <access token>`. Renew and complete go to the URL of the job message's `SystemVssConnection` endpoint, with the `AccessToken` parameter of that endpoint as the bearer token ([src/Runner.Listener/JobDispatcher.cs:1244-1250][job-connection]). In the recorded job both URLs are the same.

**Measured**: the official runner requested a new access token before each of its 11 acquire calls, because it loads the credentials anew for each acquire ([src/Runner.Listener/Runner.cs:726-731][am-acquire]).

| Call | Request body | Response | Source | Fixture |
| --- | --- | --- | --- | --- |
| `POST {run_service_url}/acquirejob` | `{jobMessageId, runnerOS, billingOwnerId}` | 200, the job message | [src/Sdk/RSWebApi/RunServiceHttpClient.cs:70-121][rs-acquire] | [official](../tests/fixtures/protocol/official/post-acquirejob-200-basic.json) |
| `POST {job url}/renewjob` | `{planId, jobId}` | 200, `{lockedUntil}` | [src/Sdk/RSWebApi/RunServiceHttpClient.cs:184-229][rs-renew] | [official](../tests/fixtures/protocol/official/post-renewjob-200.json) |
| `POST {job url}/completejob` | `{planId, jobId, conclusion, outputs, stepResults, annotations, telemetry, billingOwnerId}` | 204 | [src/Sdk/RSWebApi/RunServiceHttpClient.cs:123-182][rs-complete] | [official](../tests/fixtures/protocol/official/post-completejob-204.json) |

- **Source**: an error body names its error only when `source` is `actions-run-service`; the error is then read from `statusCode`, not from the HTTP status ([src/Sdk/RSWebApi/RunServiceHttpClient.cs:237-258][rs-error]). acquirejob reads 404, 409 and 422; renewjob and completejob read 404.
- **Source**: every call goes through `RetryRequest` (5 attempts, 5 to 15 seconds apart). acquirejob is not retried after 404, 409 or 422, renewjob after 404, completejob after 401 or 404 ([src/Runner.Common/RunServer.cs:63-102][run-server]).
- **Source**: when the worker cannot start, the runner completes the job with `conclusion` `failed`, null outputs and step results, and one annotation built from the issue ([src/Runner.Listener/JobDispatcher.cs:1208-1226][force-fail]). `CompleteJobRequest` leaves null members out, and Json.NET writes enum names in camel case, as the recorded `"conclusion":"succeeded"` shows.
- **Source**: for a completed step execution context, `stepResults` holds `external_id`, `number`, `name`, `action_name`, `ref`, `type`, `status`, `conclusion`, `started_at`, `completed_at` (UTC ISO 8601, trimmed 7-digit fraction with `Z`) and `annotations` built from up to 10 non-whitespace issues per type ([src/Runner.Worker/ExecutionContext.cs:565-596][complete-steps]). Job-level issues go into `annotations` only when `actions_send_job_level_annotations` is `true` ([:598-615][complete-annotations]). `outputs` maps non-empty, unmasked evaluated `jobOutputs` as `{value, isSecret}` ([src/Runner.Worker/JobExtension.cs:803-830][complete-outputs]), and empty `telemetry` leaves the field out of the body ([src/Runner.Worker/JobRunner.cs:318-333][complete-body]).
- **Source**, host job hooks: when `ACTIONS_RUNNER_HOOK_JOB_STARTED` or `ACTIONS_RUNNER_HOOK_JOB_COMPLETED` is set, the runner injects `"Set up runner"` (before container start) and registers `"Complete runner"` (before container stop, so LIFO post-job execution stops containers first and runs `"Complete runner"` second) directly on the host with condition `always()` ([src/Runner.Worker/JobExtension.cs:304-332][hooks-ext], [:573-582][hooks-post], [src/Runner.Worker/JobHookProvider.cs:38-93][hooks-provider]). OpenRunner skips `"Initialize containers"` if `"Set up runner"` fails.
- OpenRunner deviations (not runner behaviour):
  - Rejects fork pull request jobs (`github.event.pull_request.head.repo.fork == true`) on registrations named in `fork_pull_requests_disabled` before any container is created.
  - Cleans the host workspace inside `"Stop containers"` (`docker exec --user 0`, falling back to a one-shot `docker run --rm --user 0` cleanup container when needed) and verifies that the host workspace is empty.
- **Source**, macOS (Apple Silicon `ARM64`) and Linux (`X64`, `ARM64`) execution modes: OpenRunner reports `os = "macOS"` (labels `self-hosted,macOS,ARM64`) on macOS and `os = "Linux"` (`self-hosted,Linux,<arch>`) on Linux, sending matching `runnerOS` in `acquirejob`. Under the default `execution_mode = "auto"`, plain jobs run on the host without Docker (`"Initialize containers"` and `"Stop containers"` omitted): macOS selects pinned `darwin-arm64` Node.js bundles (`node20_darwin` and `node24_darwin`), while Linux detects host `glibc` or `musl` (`/lib/ld-musl-*.so.1`) to select pinned Linux bundles (`node20`/`node24` or `node20_alpine`/`node24_alpine`). Jobs with `jobContainer` or non-empty `jobServiceContainers` promote to Docker container execution (using `default_image` when only `services:` is set, and skipping `/proc/1/cgroup` when absent on macOS), and `uses:` Docker/Dockerfile actions run via the `docker` CLI. Setting `execution_mode = "container"` runs all jobs inside Docker containers. Under `execution_mode = "host"`, macOS matches the official runner refusers `"Container operations are only supported on Linux runners"` ([src/Runner.Worker/ContainerOperationProvider.cs:51][container-ops-linux]) and `"Container action is only supported on Linux"` ([src/Runner.Worker/Handlers/ContainerActionHandler.cs:36][container-action-linux]), while Linux fails them with `"Container operations are disabled in host execution mode"` and `"Container action is disabled in host execution mode"`. At startup, crash cleanup follows each registration's `execution_mode`: `host` skips Docker completely, `auto` cleans stale labeled containers and networks silently when Docker is reachable without warning if unavailable, and `container` warns on missing Docker, while all modes clean `_temp` and stale workspaces (preserving `_actions` and `_tool`).

- The job message has the top-level fields `billingOwnerId, contextData, defaults, environmentVariables, fileTable, jobContainer, jobDisplayName, jobId, jobName, jobOutputs, jobServiceContainers, lockedUntil, mask, messageType` and more. Fixtures for each recorded job: [basic](../tests/fixtures/protocol/official/post-acquirejob-200-basic.json), [secrets](../tests/fixtures/protocol/official/post-acquirejob-200-secrets.json), [producer](../tests/fixtures/protocol/official/post-acquirejob-200-producer.json), [consumer](../tests/fixtures/protocol/official/post-acquirejob-200-consumer.json), [container](../tests/fixtures/protocol/official/post-acquirejob-200-container.json), [services](../tests/fixtures/protocol/official/post-acquirejob-200-services.json), [action](../tests/fixtures/protocol/official/post-acquirejob-200-action.json), [long](../tests/fixtures/protocol/official/post-acquirejob-200-long.json), [pull-request](../tests/fixtures/protocol/official/post-acquirejob-200-pull-request.json).
- **Measured**: each step carries a `condition` string, and the server writes it. A step without `if` has `success()`, `if: false` arrives as `success() && (false)`, and `if: cancelled()` arrives as `cancelled()`. The runner evaluates the text as sent and adds no default ([src/Runner.Worker/StepsRunner.cs:217-228][step-condition]). A step without `id` gets the context name `__run`, `__run_2` and so on, and a `uses: actions/checkout` step gets `__actions_checkout` (fixtures [basic](../tests/fixtures/protocol/official/post-acquirejob-200-basic.json), [long](../tests/fixtures/protocol/official/post-acquirejob-200-long.json), [action](../tests/fixtures/protocol/official/post-acquirejob-200-action.json)).
- The runner renews the job every 60 seconds ([src/Runner.Listener/JobDispatcher.cs:748-852][renew-loop]). It does not start the job until the first renew succeeds ([src/Runner.Listener/JobDispatcher.cs:380-414][renew-first]).
- **Source**, renew errors: a 404 ends the renew at once. Before the first renew succeeds, any other error is retried at most 5 times, 1 to 10 seconds apart. After it, any other error is retried until the `lockedUntil` of the last renew plus 5 minutes has passed: 5 to 15 seconds apart for the first 5 errors in a row, 15 to 30 seconds apart after them. A success resets the count ([src/Runner.Listener/JobDispatcher.cs:769-848][renew-errors]).
- **Source**: when the renew ends before the job, the job is abandoned. The worker is cancelled, and the runner writes `Job {name} completed with result: Abandoned` ([:612-615][abandon], [:700-702][abandon-line]).
- **Source**: the error branch reads `request.LockedUntil`, but `request` is declared null and never assigned ([:748-810][renew-null]). An error after the first successful renew therefore throws, and the job is abandoned. OpenRunner applies the intent of the code: it keeps the `lockedUntil` of the last successful renew, and without one the first error ends the renew.
- **Measured**: the `lockedUntil` of a renew answer is an ISO 8601 UTC time with `Z` and 7 to 9 fraction digits (official runner: 11 answers with 9, 1 with 8; github-act-runner: 11 with 9, 1 with 7). The `lockedUntil` of the job message has no zone and no fraction. Counted in the raw captures; the scrubbed fixtures replace the value ([official](../tests/fixtures/protocol/official/post-renewjob-200.json), [github-act-runner](../tests/fixtures/protocol/github-act-runner/post-renewjob-200.json)).
- OpenRunner deviation (not runner behaviour): a renew answer that repeats a member name is refused and counts as a failed renew. Json.NET keeps the last value ([Newtonsoft.Json JsonSerializerInternalReader.cs:2344-2444][jsonnet-populate]).
- **Source**: for a run service job the listener sends no completejob; the worker does ([:1124-1128][rs-no-complete]). A job cancelled while its first renew is pending therefore ends without a completejob ([:401-417][cancel-first]).
- **Measured** errors with github-act-runner: acquirejob 404 `job was canceled` ([fixture](../tests/fixtures/protocol/github-act-runner/post-acquirejob-404.json)), acquirejob 409 `job assignment is invalid: MissingKey` ([fixture](../tests/fixtures/protocol/github-act-runner/post-acquirejob-409.json)), renewjob 404 ([fixture](../tests/fixtures/protocol/github-act-runner/post-renewjob-404.json)), completejob 404 ([fixture](../tests/fixtures/protocol/github-act-runner/post-completejob-404.json)). The official runner had none of these errors.
- **Measured** with github-act-runner: the broker sent two `RunnerJobRequest` messages for the same job, one while the runner polled with `Online` and one with `Busy`. The acquirejob call for the second message returned 409 or 404. The official runner received one job request per job.
- **Measured**: before a job with an action, the official runner resolved the action with `POST https://launch.actions.githubusercontent.com/actions/build/{plan}/jobs/{job}/runnerresolve/actions`, body `{actions}`, response `{actions, errors}`. Fixture: [official](../tests/fixtures/protocol/official/post-actions-build-jobs-runnerresolve-actions-200.json).

## 6. Logs and step status

The results service is a Twirp API on `results-receiver.actions.githubusercontent.com`. Paths: [src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:615-623][results-paths]. All calls are `POST` with `Authorization: Bearer <token>`. The base URL is the job variable `system.github.results_endpoint`, and the token is the `AccessToken` of the system connection in the job message; without both the runner starts no results client ([src/Runner.Common/JobServerQueue.cs:121-138][results-token]).

| Method | Request body | Response | Fixture |
| --- | --- | --- | --- |
| `github.actions.results.api.v1.WorkflowStepUpdateService/WorkflowStepsUpdate` | `{steps[{external_id, number, name, status, started_at, completed_at, conclusion}], change_order, workflow_job_run_backend_id, workflow_run_backend_id}` | `{ok}` | [official](../tests/fixtures/protocol/official/post-twirp-github-actions-results-api-v1-WorkflowStepUpdateService-WorkflowStepsUpdate-200.json) |
| `results.services.receiver.Receiver/GetStepLogsSignedBlobURL` | `{workflow_run_backend_id, workflow_job_run_backend_id, step_backend_id}` | `{logs_url, soft_size_limit, blob_storage_type}` | [official](../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-GetStepLogsSignedBlobURL-200.json) |
| `results.services.receiver.Receiver/CreateStepLogsMetadata` | `{workflow_run_backend_id, workflow_job_run_backend_id, step_backend_id, uploaded_at, line_count}` | `{ok}` | [official](../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-CreateStepLogsMetadata-200.json) |
| `results.services.receiver.Receiver/GetJobLogsSignedBlobURL` | `{workflow_run_backend_id, workflow_job_run_backend_id}` | `{logs_url, blob_storage_type}` | [official](../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-GetJobLogsSignedBlobURL-200.json) |
| `results.services.receiver.Receiver/CreateJobLogsMetadata` | `{workflow_run_backend_id, workflow_job_run_backend_id, uploaded_at, line_count}` | `{ok}` | [official](../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-CreateJobLogsMetadata-200.json) |
| `results.services.receiver.Receiver/GetStepSummarySignedBlobURL` | `{workflow_run_backend_id, workflow_job_run_backend_id, step_backend_id}` | `{summary_url, soft_size_limit, blob_storage_type}` | [official](../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-GetStepSummarySignedBlobURL-200.json) |
| `results.services.receiver.Receiver/CreateStepSummaryMetadata` | `{workflow_run_backend_id, workflow_job_run_backend_id, step_backend_id, uploaded_at, size}` | `{ok}` | [official](../tests/fixtures/protocol/official/post-twirp-results-services-receiver-Receiver-CreateStepSummaryMetadata-200.json) |
| `results.services.receiver.Receiver/GetJobDiagLogsSignedBlobURL` | `{workflow_run_backend_id, workflow_job_run_backend_id}` | `{diag_logs_url, blob_storage_type}` |  |

- **Source**, diagnostic logs: when `ACTIONS_RUNNER_DEBUG` is enabled, `"Complete job"` zips the worker diagnostic log, asks `GetJobDiagLogsSignedBlobURL` for `{diag_logs_url, blob_storage_type}` and uploads the archive as one blob without a metadata call ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:85-96][results-diag-url], [:503-513][results-diag-upload], [:622][results-paths]).

- Times: `uploaded_at`, `started_at` and `completed_at` use `yyyy-MM-dd'T'HH:mm:ss.fffK` in UTC, so three fraction digits and `Z` ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:613][results-time]). **Measured**: every recorded value has this shape.
- **Measured**: `soft_size_limit` arrives as a JSON string of digits, as protobuf JSON writes a 64-bit integer. The runner compares it only with the size of a step summary and refuses a larger summary; step and job logs are not compared with it ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:396-412][results-limit]).
- Upload: the job variable `system.github.results_upload_with_sdk` selects the Azure SDK path; without it the runner sends its own request with `x-ms-blob-type` ([src/Runner.Common/JobServerQueue.cs:137-138][results-token], [src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:226-289][results-sdk]). **Measured**: the variable was `true` in all 11 jobs of the first recordings, whose logs were all shorter than one block, and each of their 69 uploads was one `PUT {signed URL}` without an added query, response 201. The headers were `x-ms-blob-type: BlockBlob`, `If-None-Match: *`, `Content-Type: application/octet-stream`, `Accept: application/xml`, `x-ms-version`, `x-ms-client-request-id` (a GUID) and `x-ms-return-client-request-id: true`; log uploads also had `x-ms-blob-content-type: text/plain`. The 67 log bodies start with a byte order mark; the 2 step summary bodies do not. Fixture: [official](../tests/fixtures/protocol/official/put-root-201.json).
- Upload paths (source): the SDK path is taken only when the variable is `true` and `blob_storage_type` is `BLOB_STORAGE_TYPE_AZURE`. The other path is a `PUT` through the results client: the VSS retry handler, the 100 s timeout, no `Authorization` header, `x-ms-blob-type: BlockBlob` only for an Azure blob, the log content type as `Content-Type`, and any 2xx is a success ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:226-289][results-sdk]). Neither path sends the results token; the query of the signed URL is the credential.
- SDK path (source, [Azure.Core][az-core] and [Azure.Storage][az-storage] of azure-sdk-for-net at the commits the links name): 4 attempts, because the runner sets 3 retries, and 30 s per attempt ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:198-205][results-sdk-options], [:626-627][results-sdk-constants]). Retried: every transport error, the attempt timeout, 408, 429, 500, 502, 503, 504, and a 4xx or 5xx answer whose `x-ms-error-code` or `x-ms-copy-source-error-code` is `InternalError`, `OperationTimedOut` or `ServerBusy` (compared case-sensitively). The wait before retry n is 800 ms × 2^(n-1), scaled by a random 80 to 120 percent, at most 60 s, and never shorter than the wait the server asks for in `retry-after-ms`, `x-ms-retry-after-ms` (milliseconds) or `Retry-After` (seconds or an HTTP date); the server's wait has no upper bound. Only 201 is a success: 409 `BlobAlreadyExists` is an error and is not retried. One `x-ms-client-request-id` serves all attempts of an upload.
- Live log: the job message names a feed URL (`FeedStreamUrl`, [src/Runner.Common/JobServerQueue.cs:132][feed]). **Measured**: the official runner opened `wss://results-receiver.actions.githubusercontent.com/_ws/ingest.sock` (101) and sent text frames `{value, stepId, startLine, count}`, where `value` is a list of log lines. `startLine` is the step log line number of the first line in the frame ([src/Runner.Worker/ExecutionContext.cs:1105][feed-line]). In the recorded basic job each step sent one frame, `startLine` was 1, `count` equalled the `line_count` the runner later sent for the step log, and the lines carried no time. Fixture: [official](../tests/fixtures/protocol/official/get-ws-ingest-sock-101.json).
- Log line: the runner writes `{UTC time in round-trip format} {masked text}` ([src/Runner.Common/Logging.cs:86][log-line]). **Measured** in the downloaded log of the recorded basic run: the first line starts with a byte order mark, then a time with seven fraction digits and `Z` (`yyyy-MM-ddTHH:mm:ss.fffffffZ`), a space and the text.
- Log blocks (source): the runner writes each step log and the job log to block files. It counts the UTF-8 bytes of each line without the line break and closes a block when the count reaches 2 MiB; it opens the next block file at once, and each block file starts with its own byte order mark ([src/Runner.Common/Logging.cs:73-166][log-block]). A log of one block goes as a block blob. A log of more blocks goes as an append blob: its first block creates the blob and appends to it, each later block appends, and the last block also seals the blob. Each block asks for a new signed URL first, and the metadata call goes only after the last block ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:291-395][results-append], [:424-501][results-log-file]). Without the SDK the runner seals with the last append (`comp=appendblock&seal=true` and `x-ms-blob-sealed`) instead of a separate request.
- Queues (source): a run service job starts the job server queue with `resultsServiceOnly: true` ([src/Runner.Worker/JobRunner.cs:85][queue-start]), so no pipelines timeline call is made. Log blocks go through one first-in first-out queue with one consumer: each pass takes up to 11 blocks, then waits 1000 ms; a failed upload is logged and the next block still goes ([src/Runner.Common/JobServerQueue.cs:522-610][queue-results]). A block of the record whose id is the job id goes to the job log calls, every other block to the step log calls. A block file is deleted only after its signed URL, blob and metadata calls succeeded ([:979-1007][queue-delete]). Step records go through a second queue: each pass takes up to 26 records, joins the records of one id into one (each later non-null value wins; order and parent stay), then waits 500 ms ([:627-670][queue-timeline], [:779-882][queue-merge], [:33-35][queue-delays]). A failed `WorkflowStepsUpdate` is logged and not sent again ([:701-720][queue-timeline]). At the end of the job the queues are drained in this order without the pass limit: live log, results uploads, step records ([:201-220][queue-drain]); then the live log socket is closed ([:225-226][queue-dispose]).
- Live log queue (source): a line is queued only when it is not empty and the queue holds fewer than 1024 lines; a line longer than 1024 UTF-16 units keeps its first 1024 units and gets `...` ([src/Runner.Common/JobServerQueue.cs:237-254][feed-enqueue], [:93][feed-limits]). The step log line number goes with the line ([src/Runner.Worker/ExecutionContext.cs:1099-1120][feed-write]). Each pass takes lines until it has more than 500, groups them by step in the order each step first appears, and sends each step's lines in messages of 100 lines; `startLine` is the number of the first line of the message. A pass waits 250 ms for the first 240 passes, then 500 ms. Each message has 60 s; a failure is traced and the next message still goes. The drain takes every queued line but sends only the last two messages of each step ([:336-449][feed-queue], [:32-33][feed-delays], [:92][feed-limits]).
- Live log socket (source, [src/Runner.Common/ResultsServer.cs:158-310][feed-socket]): the upgrade request carries `Authorization: Bearer {token}`, the token of the results calls, and the runner's `User-Agent`. The runner starts the connect when the queue starts: up to 3 attempts of at most 30 s each. The first message waits for that connect. A message is the indented JSON of `{value, stepId, startLine, count}` (`StringUtil.ConvertToJson`) in UTF-8, sent as one text message in fragments of 1024 bytes. A failed fragment is tried up to 3 times per message; after each failure the runner makes a new client and starts its connect after a random wait of 100 to 499 ms, without waiting for it. After an undelivered message the runner drops its client; the connects it started still run after their wait, a connect that finds no client makes a new one, and the next message waits for the last connect, so it can find an open socket. When 10 minutes have passed since the last failed connect, the runner also starts a new connect at once. The 60 s of a message reach only the sends. At the end the runner sends a close frame and does not wait for it.
- **Measured** with the runner's own serializer in a .NET container ([tools/expr-probe](../tools/expr-probe/README.md)): the message bytes and fragments of 9 cases, among them JSON escapes, an empty line, a cut line, a surrogate pair cut by the limit, a step id in upper case and a character split across two fragments. A pair cut by the limit leaves a lone surrogate, which UTF-8 writes as U+FFFD; the step id is written in lower case. Fixtures: [cases.jsonl](../tests/fixtures/feed/cases.jsonl), [frames.jsonl](../tests/fixtures/feed/frames.jsonl).
- OpenRunner deviations (not runner behaviour):
  - The runner's retry sends on a client whose connect it has not awaited, so the retry fails ([:241-268][feed-socket]). OpenRunner waits the random time, connects and sends the whole message again, 3 tries in all. After an undelivered message OpenRunner has no socket and no pending connect.
  - The runner connects again at once after 10 minutes only when a connect failed. OpenRunner connects again only after 10 minutes, counted from any lost socket, a failed send included.
  - OpenRunner's 60 s cover the whole message: the waits, the connects and the sends.
  - OpenRunner refuses a feed URL that is not `wss://`, so the token never goes over plain text; `ClientWebSocket` also takes `ws://`.
  - The upgrade request carries OpenRunner's own `User-Agent`, as every OpenRunner request does.
  - The runner never reads its socket. Before each send OpenRunner reads what the server has already sent: a close ends the socket before a message goes into it, and a ping gets its answer. A server frame larger than 125 bytes, the control frame limit of RFC 6455 section 5.5, ends the socket.
  - OpenRunner refuses an upgrade answer without status 101, `Upgrade: websocket`, an `upgrade` token in `Connection`, or the `Sec-WebSocket-Accept` of its key (RFC 6455 section 4.1).
  - The close is final: a message after it neither connects nor sends.
  - OpenRunner awaits the connect before the first pass, outside the 60 s message limit. Meanwhile the lines wait in the queue, and a line that comes when the queue holds 1024 lines is dropped. The runner takes the lines of the first pass and then waits for the connect.
- **Measured** append blob path, in a recorded job whose step printed 30000 lines of 111 characters. The job had `system.github.results_upload_with_sdk` set to `true`, so this is the SDK path:
  - Create: `PUT {signed URL}` without a body, `Content-Length: 0`, `x-ms-blob-type: AppendBlob`, `x-ms-blob-content-type: text/plain`, `If-None-Match: *` and no `Content-Type`; response 201. Fixture: [official](../tests/fixtures/protocol/official/put-root-201-appendblob.json).
  - Append: the signed URL with the query `comp=appendblock` added, `Content-Type: application/octet-stream`, no `x-ms-blob-*` header, and the block file as the body, so `Content-Length` is the byte length of the file; response 201. Fixture: [official](../tests/fixtures/protocol/official/put-root-201-appendblock.json).
  - Seal: the signed URL with the query `comp=seal` added, without a body, `Content-Length: 0` and no `Content-Type`; response 200. Fixture: [official](../tests/fixtures/protocol/official/put-root-200-seal.json).
  - All three also had `Accept`, `x-ms-version`, `x-ms-client-request-id` and `x-ms-return-client-request-id` as in the block blob upload.
  - Each of the 6 append bodies started with a byte order mark, so the sealed blob holds one at the start of each block.
  - A block of 14980 output lines of 140 counted bytes each closed at 2097200 bytes; its file had 2112183 bytes, the lines with their line breaks and the 3 bytes of the byte order mark. 14979 such lines are below 2 MiB, so the count leaves out the line break.
  - `line_count` in the metadata call is the line count of all blocks of the log: 30007 for the step (14984, 14980 and 43 lines) and 30029 for the job (14993, 14980 and 56 lines).
  - The uploads went in the order the blocks closed: job log create and append, step log create and append, job log append, step log append, the last step log append and seal, `CreateStepLogsMetadata`; then the two later steps of one block each as block blobs with their metadata; then the last job log append and seal, `CreateJobLogsMetadata`, `WorkflowStepsUpdate` and completejob.
  - The append and seal URLs put `comp` before the signed query: the SDK keeps the signed query apart and adds it after its own query ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:181-224][results-sas]).
  - **Live verified**: OpenRunner completed a 30000-line multi-block job (`> 2 MiB` step output) through the AppendBlob create, append and seal sequence on GitHub.
- SDK append blob success (source, [Azure.Storage][az-storage] `AppendBlobRestClient.cs`): create and append succeed only with 201, seal only with 200. Each operation has its own `x-ms-client-request-id` and its own retries. The runner passes no append position, so a retried append can add a block twice.
- **Measured** append blob path without the SDK, with the runner's own `ResultsHttpClient` in a .NET container against a local handler ([tools/expr-probe](../tools/expr-probe/README.md)). Fixture: [plain-upload.jsonl](../tests/fixtures/blob/plain-upload.jsonl).
  - The first block of a log with more blocks sends nothing: building the create request throws `FormatException: Cannot add value because header 'Content-Type' does not support multiple values.`, for an Azure blob and for an unspecified one. The runner adds the log content type to a `StringContent("")`, which already has `text/plain; charset=utf-8` ([src/Sdk/WebApi/WebApi/ResultsHttpClient.cs:325-351][results-plain-create]).
  - A later block is a `PUT` to the signed URL text followed by `&comp=appendblock`, and by `&seal=true` for the last block. The escapes of the signed query stay as they are. For an Azure blob the request has `x-ms-blob-sealed: False`, or `True` for the last block; for an unspecified blob it has no content header. No request has a `Content-Type`.
  - A log of one block goes as before: `x-ms-blob-type: BlockBlob` for an Azure blob only, and `Content-Type: text/plain`.
- OpenRunner deviation (not runner behaviour; what the runner does instead is measured in [plain-upload.jsonl](../tests/fixtures/blob/plain-upload.jsonl)): without the SDK OpenRunner sends the create request the runner builds, so that a log of more blocks reaches the blob: `PUT {signed URL}` without a body, `Content-Length: 0`, `Content-Type` as the log content type (`text/plain; charset=utf-8` without one), and `x-ms-blob-type: AppendBlob` for an Azure blob only. Append and seal follow the measured requests. OpenRunner puts `comp` in the query; a fragment of the signed URL is never sent.
- **Measured** order of the recorded basic job, seconds from the acquirejob request:
  1. acquirejob (0.0), renewjob (1.1).
  2. The connectivity checks `broker/health`, `run/health`, `token/ready` and `broker/_ws/ping.sock` (2.0 to 2.3). `ingest.sock` opened at 2.0.
  3. `WorkflowStepsUpdate` (2.5).
  4. All 9 feed frames went out between 2.191 and 2.194.
  5. For each of the 9 steps with a log, one after the other (3.2 to 10.4): `GetStepLogsSignedBlobURL`, the blob `PUT`, `CreateStepLogsMetadata`. The steps are "Set up job", the 7 steps that ran and "Complete job". The skipped step has no log. The step summary (`GetStepSummarySignedBlobURL`, `PUT`, `CreateStepSummaryMetadata`) came after the fourth step log.
  6. `GetJobLogsSignedBlobURL`, `PUT`, `CreateJobLogsMetadata` (10.4 to 11.0).
  7. A second and last `WorkflowStepsUpdate` (11.0). `ingest.sock` closed at 11.3.
  8. completejob (11.6).

## 7. Cancellation

- **Measured**: for each of two cancelled jobs, the broker sent four `JobCancellation` messages while the runner polled with `Busy`. The body is `{jobId, timeout}`. Fixture: [official](../tests/fixtures/protocol/official/get-message-200-JobCancellation.json).
- **Measured**: the running step was cancelled, a step with `if: cancelled()` ran, and the session stayed valid.
- **Measured**: `timeout` is a .NET `TimeSpan` in the form `d.hh:mm:ss.ffff`: days, hours, minutes, seconds and four fraction digits. Read in the raw capture; the scrubbed [fixture](../tests/fixtures/protocol/official/get-message-200-JobCancellation.json) replaces the value.
- **Source**: the runner looks the `jobId` up among its running jobs and ignores a cancellation for any other job ([src/Runner.Listener/JobDispatcher.cs:140-158][cancel-dispatch]). `timeout` is the time the worker gets to stop. It counts as at least 60 seconds, and the worker is killed 15 seconds before it ends ([:1277-1285][cancel-kill]).
- OpenRunner deviations (not runner behaviour):
  - The runner throws on a body it cannot read (not JSON, not an object, `null`, a `jobId` that is not a GUID string) and stops. OpenRunner writes an error line, and the running job goes on.
  - Json.NET keeps the last value of a repeated member name ([JsonSerializerInternalReader.cs:2344-2444][jsonnet-populate]); OpenRunner refuses the body.
  - OpenRunner reads `timeout` as a constant .NET `TimeSpan` string and enforces `max(timeout, 60 s) - 15 s`; missing `timeout` defaults to `0`, while non-string or invalid `timeout` values are rejected and leave the running job unaffected.

## 8. Removal

- Pipelines path (**measured**): runner-registration with `runner_event=remove` (1.1), then `DELETE {tenant}/_apis/distributedtask/pools/0/agents/{id}`, response 204. The runner sends pool `0`; the server ignores the pool ([src/Runner.Common/RunnerServer.cs:251-254][rs-delete-agent]). Fixture: [official](../tests/fixtures/protocol/official/delete-apis-distributedtask-pools-agents-204.json).
- Runner-admin path (**source**): `DELETE {entity}/runners/{id}` with a remove token ([src/Runner.Common/RunnerDotcomServer.cs:106-110][dot-delete], [src/Runner.Listener/Configuration/ConfigurationManager.cs:558-563][cm-remove]). Fixture: [source](../tests/fixtures/protocol/source/delete-actions-runners.json).

## Other recorded traffic

The official runner also made these requests. This document does not use them.

| Request | Fixture |
| --- | --- |
| `GET https://api.github.com/_dns` | [official](../tests/fixtures/protocol/official/get-dns-200.json) |
| `GET https://api.github.com/zen` | [official](../tests/fixtures/protocol/official/get-zen-200.json) |
| `GET https://broker.actions.githubusercontent.com/health` | [official](../tests/fixtures/protocol/official/get-health-200.json) |
| `GET https://token.actions.githubusercontent.com/ready` | [official](../tests/fixtures/protocol/official/get-ready-204.json) |
| Action download: a 302 from `api.github.com` to `codeload.github.com` | [302](../tests/fixtures/protocol/official/get-root-302.json), [200](../tests/fixtures/protocol/official/get-root-200.json), [archive](../tests/fixtures/protocol/official/get-actions-200.json) |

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
