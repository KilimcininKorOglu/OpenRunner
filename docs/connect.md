---
title: Connect a GitHub App
search:
  exclude: true
---

# Connect a GitHub App

This page registers the GitHub App of one OpenRunner server in your GitHub account. You get its address from the command [`openrunner app connect`](cli.md#openrunner-app-connect) or from the MCP tool `connect_github_app` of the server.

The address carries the request of the server, and only your browser reads it. The page sends the request to GitHub and nothing to any other server.

<div id="connect-none" data-connect>
<p><strong>This address carries no request of a server.</strong> Run <code>openrunner app connect</code> on the server and open the whole address that it prints.</p>
</div>

<div id="connect-start" data-connect hidden>
<p>The server asks GitHub for a private App with the name <strong id="connect-name"></strong>. The App may manage the self-hosted runners of the repositories that you choose for it, and nothing else.</p>
<p><button id="connect-send" class="md-button md-button--primary" type="button">Continue on GitHub</button></p>
<p>GitHub asks you to confirm the App and then brings you back to this page.</p>
</div>

<div id="connect-answer" data-connect hidden>
<p><strong>GitHub registered the App.</strong> Enter this text in the command, or give it to the AI client that gave you the address:</p>
<pre><code id="connect-text"></code></pre>
<p>The text is good for one hour and for one use. Close this page after you used it.</p>
</div>

<noscript><p>This page needs JavaScript.</p></noscript>

<script type="module" src="../assets/connect.js"></script>
