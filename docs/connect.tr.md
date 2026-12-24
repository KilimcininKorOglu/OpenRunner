---
title: GitHub App Bağlama
search:
  exclude: true
---

# GitHub App Bağlama

Bu sayfa, bir OpenRunner sunucusunun GitHub App'ini GitHub hesabınıza kaydeder. Sayfanın adresini [`openrunner app connect`](cli.tr.md#openrunner-app-connect) komutu veya sunucunun `connect_github_app` MCP tool'u verir.

Adres sunucunun isteğini taşır ve onu yalnızca tarayıcınız okur. Sayfa isteği GitHub'a gönderir, başka hiçbir sunucuya bir şey göndermez.

<div id="connect-none" data-connect>
<p><strong>Bu adres bir sunucu isteği taşımıyor.</strong> Sunucuda <code>openrunner app connect</code> komutunu çalıştırın ve komutun yazdığı adresin tamamını açın.</p>
</div>

<div id="connect-start" data-connect hidden>
<p>Sunucu, GitHub'dan <strong id="connect-name"></strong> adında özel bir App istiyor. App yalnızca sizin seçtiğiniz repoların self-hosted runner'larını yönetebilir.</p>
<p><button id="connect-send" class="md-button md-button--primary" type="button">GitHub'da devam et</button></p>
<p>GitHub, App'i onaylamanızı ister ve ardından sizi bu sayfaya geri getirir.</p>
</div>

<div id="connect-answer" data-connect hidden>
<p><strong>GitHub App'i kaydetti.</strong> Bu metni komuta girin veya adresi size veren yapay zekâ istemcisine verin:</p>
<pre><code id="connect-text"></code></pre>
<p>Metin bir saat geçerlidir ve bir kez kullanılır. Kullandıktan sonra bu sayfayı kapatın.</p>
</div>

<noscript><p>Bu sayfa JavaScript gerektirir.</p></noscript>

<script type="module" src="../../assets/connect.js"></script>
