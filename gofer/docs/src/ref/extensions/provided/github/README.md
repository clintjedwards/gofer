# Github <small>_Extension_</small>

The Github extension starts Gofer pipelines on Github's push, pull request, and release events, and reports each run
back to Github as a check on the commit it ran for, with its tasks, the end of any failed task's output, and buttons
to cancel or re-run it.

<div class="box danger">
  <div class="text">
  <strong>Danger:</strong>

  <p>

  The Github extension requires the [external events feature](../../../server_configuration/external_events.md) of
  Gofer in order to accept webhooks from Github's servers. This requires your application to take traffic from external,
  potentially unknown sources.

  Visit the [external events page](../../../server_configuration/external_events.md) for more information on how to
  configure Gofer's external events endpoint.

  If Github is your only external extension, to increase security consider
  [limiting the IP addresses](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/about-githubs-ip-addresses)
  that can access Gofer's external events endpoint.
  </p>
  </div>
</div>

## Quick start

1. [Set it up](setup.md): create a Github app, install it on your repositories, and add the extension to Gofer's
   config. The setup page has a form that creates the app for you.
2. [Subscribe a pipeline](subscriptions.md) to a repository's events:

   ```bash
   gofer pipeline subscribe simple github run-tests \
       -s "repository=clintjedwards/experimental" \
       -s "events=push,pull_request" \
       -s "branches=main"
   ```

3. Check out the commit the run is for with the SDK's checkout task, which uses the [variables](variables.md) the
   extension passes in. The tasks that depend on it find the code in `/gofer/run/repo`:

   ```go
   pipeline.Task(sdk.CheckoutTask("checkout", "https://github.com/clintjedwards/experimental.git"))
   ```

## In this section

- [Setup](setup.md): creating the Github app, installing the extension, and the extension's settings. For whoever
  runs Gofer.
- [Subscriptions](subscriptions.md): which events start runs, filtering by branch, tag, and path, pull requests from
  forks, and cancelling superseded runs.
- [Checks](checks.md): what each run's check on Github shows, its buttons, and what happens when the extension
  restarts.
- [Variables](variables.md): what the extension passes to each task, and how to check out the code, including from
  private repositories.

<style>
.box {
    padding: 10px 15px;
    margin: 10px 0;
    align-items: center;
}

.note {
    border-left: 5px solid #0074d9;
}

.danger {
    border-left: 5px solid #FF6961;
}
</style>
