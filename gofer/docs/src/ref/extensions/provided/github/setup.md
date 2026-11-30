# Setting up the Github extension

The Github extension isn't installed by default. It needs a
[Github app](https://docs.github.com/en/developers/apps/getting-started-with-apps/about-apps) of your own, which is
how Github sends it webhooks and lets it report checks. Once the app exists, you'll have everything you need to
configure the extension.

## 1. Create the Github app

Fill this in and it takes you to Github to create the app, with the webhook, permissions, and events already set.
Once you click **Create GitHub App**, Github sends you back here with the app's ID, private key, and webhook secret,
ready for the next steps.

<form id="github-app-form" class="github-app-form">
  <label>App name
    <input name="app_name" required placeholder="Gofer (example.com)">
  </label>
  <small>Github app names are unique across all of Github, so add something that's yours.</small>
  <label>Gofer's web address
    <input name="gofer_url" type="url" required placeholder="https://gofer.example.com">
  </label>
  <small>Where people reach Gofer's web UI. Each check on Github links to its run's page there.</small>
  <label>Gofer's external events address
    <input name="events_address" type="url" required placeholder="https://gofer.example.com:8081">
  </label>
  <small>Where Github can reach Gofer's <a href="../../../server_configuration/external_events.html">external events</a>
  listener. The webhook goes to <code>/api/external/github</code> on it.</small>
  <label>Organization
    <input name="org" placeholder="Leave empty to create the app on your personal account">
  </label>
  <button type="submit">Create on Github</button>
</form>

<div id="github-app-result" class="github-app-form" hidden>
  <strong id="github-app-result-title"></strong>
  <p id="github-app-result-error" hidden></p>
  <div id="github-app-result-details" hidden>
    <p>Next, <a id="github-app-install-link">install the app</a> (step 2). Its
    <a id="github-app-settings-link">settings page</a> is where you can give it a logo.</p>
    <p>This page only shows these once. If you lose them, generate a new private key and set a new webhook secret
    from the app's settings.</p>
    <label>App ID
      <input id="github-app-id" readonly>
    </label>
    <label>Webhook secret
      <input id="github-app-webhook-secret" readonly>
    </label>
    <button type="button" id="github-app-key-download">Download the private key</button>
    <p>Then store both secrets in Gofer, pasting the webhook secret when it asks:</p>
    <pre><code id="github-app-commands"></code></pre>
    <p>And add the extension to Gofer's config:</p>
    <pre><code id="github-app-config"></code></pre>
  </div>
</div>

<script>
  // Github's app manifest flow: the form posts a description of the app to Github, the person creates it there, and
  // Github sends them back here with a code that's traded for the app's ID, private key, and webhook secret. The
  // trade is made from this page, so the key and secret only ever go between Github and the person's browser.
  // https://docs.github.com/en/apps/sharing-github-apps/registering-a-github-app-from-a-manifest
  (function () {
    const stateKey = "gofer-github-app-state";
    // The trip to Github and back reloads this page, so the web address is kept here for the config it shows after.
    const goferUrlKey = "gofer-github-app-gofer-url";
    const thisPage = window.location.origin + window.location.pathname;

    document.getElementById("github-app-form").addEventListener("submit", function (event) {
      event.preventDefault();
      const fields = event.target.elements;

      const org = fields["org"].value.trim();
      const base = org
        ? "https://github.com/organizations/" + encodeURIComponent(org) + "/settings/apps/new"
        : "https://github.com/settings/apps/new";

      // Checked when Github sends the person back. Without it, anyone could send someone a link to this page with a
      // code for an app they own, and this page would hand over that app's credentials as if they were the reader's.
      const state = Array.from(crypto.getRandomValues(new Uint8Array(16)),
        (byte) => byte.toString(16).padStart(2, "0")).join("");
      try {
        sessionStorage.setItem(stateKey, state);
        sessionStorage.setItem(goferUrlKey, fields["gofer_url"].value.trim().replace(/\/+$/, ""));
      } catch (err) {
        alert("This page needs session storage to finish setting up the app, and your browser is blocking it.");
        return;
      }

      const manifest = {
        name: fields["app_name"].value.trim(),
        url: "https://gofer.clintjedwards.com",
        description: "Runs Gofer pipelines on Github events and reports their results as checks.",
        public: false,
        hook_attributes: {
          url: fields["events_address"].value.trim().replace(/\/+$/, "") + "/api/external/github",
          active: true,
        },
        redirect_url: thisPage,
        default_permissions: { checks: "write", contents: "read", pull_requests: "read", metadata: "read" },
        default_events: ["push", "pull_request", "release"],
      };

      // Github only takes a manifest as a form post, so this builds one and sends it.
      const form = document.createElement("form");
      form.method = "post";
      form.action = base + "?state=" + state;
      const input = document.createElement("input");
      input.type = "hidden";
      input.name = "manifest";
      input.value = JSON.stringify(manifest);
      form.appendChild(input);
      document.body.appendChild(form);
      form.submit();
    });

    const params = new URLSearchParams(window.location.search);
    const code = params.get("code");
    if (!code) {
      return;
    }

    // The code only works once, so it's taken out of the address bar and history.
    window.history.replaceState(null, "", thisPage + "#1-create-the-github-app");

    const result = document.getElementById("github-app-result");
    const title = document.getElementById("github-app-result-title");
    const errorText = document.getElementById("github-app-result-error");
    result.hidden = false;
    result.scrollIntoView();

    function fail(message) {
      title.textContent = "Couldn't finish setting up the app";
      errorText.textContent = message;
      errorText.hidden = false;
    }

    let expectedState = null;
    let goferUrl = null;
    try {
      expectedState = sessionStorage.getItem(stateKey);
      goferUrl = sessionStorage.getItem(goferUrlKey);
      sessionStorage.removeItem(stateKey);
      sessionStorage.removeItem(goferUrlKey);
    } catch (err) {}

    if (!expectedState || params.get("state") !== expectedState) {
      fail("Github sent you here, but not from the form on this page in this tab, so the app's details weren't " +
        "fetched. If you just created the app, its ID is on its settings page; generate a private key and set a " +
        "webhook secret there, then carry on from step 2.");
      return;
    }

    title.textContent = "Getting the app's details from Github...";

    fetch("https://api.github.com/app-manifests/" + encodeURIComponent(code) + "/conversions", {
      method: "POST",
      headers: { Accept: "application/vnd.github+json" },
    })
      .then((response) => {
        if (!response.ok) {
          throw new Error("Github answered " + response.status + ". The code from Github only lasts an hour " +
            "and works once; if the app was created, its ID is on its settings page, and you can generate a " +
            "private key and set a webhook secret there.");
        }
        return response.json();
      })
      .then((app) => {
        title.textContent = "Created " + app.name;
        document.getElementById("github-app-id").value = app.id;
        document.getElementById("github-app-webhook-secret").value = app.webhook_secret;

        // An organization's apps live under its own settings, so the settings link depends on who owns the app.
        document.getElementById("github-app-install-link").href =
          "https://github.com/apps/" + app.slug + "/installations/new";
        document.getElementById("github-app-settings-link").href = app.owner.type === "Organization"
          ? "https://github.com/organizations/" + app.owner.login + "/settings/apps/" + app.slug
          : "https://github.com/settings/apps/" + app.slug;

        const keyFile = app.slug + ".private-key.pem";
        document.getElementById("github-app-key-download").addEventListener("click", function () {
          const link = document.createElement("a");
          link.href = URL.createObjectURL(new Blob([app.pem], { type: "application/x-pem-file" }));
          link.download = keyFile;
          link.click();
          URL.revokeObjectURL(link.href);
        });

        document.getElementById("github-app-commands").textContent =
          "gofer secret global put github-app-key < ~/Downloads/" + keyFile + "\n" +
          "gofer secret global put github-app-webhook-secret";

        document.getElementById("github-app-config").textContent =
          "[[extensions.install]]\n" +
          'id = "github"\n' +
          "[extensions.install.settings]\n" +
          'app_id = "' + app.id + '"\n' +
          'app_key = "global_secret{{github-app-key}}"\n' +
          'app_webhook_secret = "global_secret{{github-app-webhook-secret}}"' +
          (goferUrl ? '\ngofer_url = "' + goferUrl + '"' : "");

        document.getElementById("github-app-result-details").hidden = false;
      })
      .catch((err) => fail(err.message));
  })();
</script>

### Creating the app by hand

If you used the form above, skip to [step 2](#2-install-the-app); it already set all of this. These are the settings
the form uses, in case you'd rather create the app by hand or check an existing one.

On the app's **General** settings page, set the **Webhook URL** to `/api/external/github` on Gofer's external events
address, like `https://gofer.example.com:8081/api/external/github`. Set the **Webhook secret** to a long random string,
like the output of `openssl rand -hex 32`, and use **Generate a private key** to get the app's key.

On its **Permissions & events** page, give it these permissions:

| Permission    | Access         | Why                                                         |
| ------------- | -------------- | ----------------------------------------------------------- |
| Checks        | Read and write | Reports runs as checks on the commit they ran for.          |
| Contents      | Read-only      | Github only sends push and release events with this, and each run's [token](variables.md) uses it to clone. |
| Pull requests | Read-only      | Github only sends pull request events with this.            |
| Metadata      | Read-only      | Every Github app has this; Github adds it if you don't.     |

Then, under **Subscribe to events** on the same page, check **Push**, **Pull request**, and **Release**. Those are the
[events the extension supports](variables.md).

## 2. Install the app

[Install the app](https://docs.github.com/en/developers/apps/managing-github-apps/installing-github-apps) on the account
or organization that owns the repositories you want Gofer to build. If you used the form, it links straight to this;
otherwise open the app from [your Github apps](https://github.com/settings/apps), or for an app an organization owns,
the organization's **Settings → Developer settings → GitHub Apps**. "Install App" is in the sidebar of the app's
settings page. Choosing only the repositories you have pipelines for keeps the app's access to a minimum.

While you're on the app's settings page, this is a good time to give it a logo under **Display information**. It's what
Github shows next to the app's checks. You're welcome to use [Gofer's](../../../../assets/logo-small.png).

Every webhook says which installation it came from, so one app can be installed on as many accounts and organizations
as you like and Gofer doesn't need to be told about them. Github only lets you install an app outside the account that
owns it if the app's "Where can this GitHub App be installed?" setting is "Any account". Webhooks from repositories no
pipeline subscribes to are ignored.

## 3. Store the secrets

Put the private key and webhook secret in Gofer's global secret store. Leaving out the value prompts for it, which
keeps it out of your shell history. If you created the app with the form in step 1, it shows these commands with your
key's file name filled in.

```bash
gofer secret global put github-app-key < ~/Downloads/myorg-gofer.2022-01-24.private-key.pem
gofer secret global put github-app-webhook-secret
```

## 4. Add the extension to Gofer's config

Add an `[[extensions.install]]` entry like the [example below](#example), with your app ID, references to the two
secrets, and `gofer_url` set to Gofer's web address so each check links to its run. The form in step 1 shows it with
these filled in. github comes with Gofer, so it doesn't need a `manifest`.

`gofer extension manifest github` prints this block for you, with every setting documented.

## 5. Reload

```bash
gofer extension reload
```

Gofer shows the extension it's about to install and its settings; confirm, and it starts. If it doesn't,
`gofer extension list` shows why and `gofer extension logs github` shows what the extension itself reported.

When it starts, the extension checks the app ID and private key with Github and won't start if Github rejects them.
Its logs then show which app it signed in as, plus a warning for each permission or event from
[step 1](#1-create-the-github-app) the app is missing. Github silently skips events an app isn't subscribed to, so
those warnings are the only sign of why a pipeline never runs.

To check that Github's webhooks reach Gofer, open the app's settings, go to **Advanced**, and redeliver the `ping`
under "Recent Deliveries". `gofer extension logs github` should show `received ping from Github`. Github sent that ping
when you created the app, before the extension was running, so it's normal for that first delivery to show as failed.

## Extension configuration

These are the settings for the extension's `[[extensions.install]]` entry in Gofer's config.

| Key                | Default  | Secret | Description                                                                                                                                         |
| ------------------ | -------- | ------ | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| app_id             | Required | no     | The Github app's ID, shown on the app's settings page.                                                                                              |
| app_key            | Required | yes    | The Github app's private key in PEM format, exactly as Github gives it to you.                                                                      |
| app_webhook_secret | Required | yes    | The webhook secret set on the Github app. Gofer uses it to verify that webhooks really came from Github. It should be a long, random string.        |
| gofer_url          |          | no     | Where people reach Gofer's web UI, like `https://gofer.example.com`. When set, each check run links to its run's page in Gofer. When not, check runs have no link. |
| check_poll_interval_seconds | 5 | no | How often, in seconds, the extension checks on a run to keep its [check](checks.md) up to date. Checking only calls Gofer; Github is only called when something about the check changed, so this doesn't affect Github's rate limits. |

Secret settings must be [global secret references](../../index.html#secrets) like `global_secret{{github-app-key}}`.

### Example

```toml
[[extensions.install]]
id = "github"
[extensions.install.settings]
app_id = "112348"
app_key = "global_secret{{github-app-key}}"
app_webhook_secret = "global_secret{{github-app-webhook-secret}}"
gofer_url = "https://gofer.example.com"
```

<style>
.github-app-form {
    display: flex;
    flex-direction: column;
    gap: 6px;
    max-width: 480px;
    margin: 16px 0;
    padding: 12px 15px;
    border-left: 5px solid #0074d9;
}

.github-app-form label {
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin-top: 6px;
    font-weight: bold;
}

.github-app-form input {
    padding: 6px 8px;
    font: inherit;
    font-weight: normal;
    color: var(--fg);
    background: var(--bg);
    border: 1px solid var(--quote-border, #ccc);
}

.github-app-form p {
    margin: 4px 0;
    font-weight: normal;
}

.github-app-form pre {
    margin: 4px 0;
}

.github-app-form button {
    align-self: flex-start;
    margin-top: 10px;
    padding: 6px 14px;
    font: inherit;
    cursor: pointer;
}
</style>
