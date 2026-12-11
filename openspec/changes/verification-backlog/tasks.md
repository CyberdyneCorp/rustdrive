## 1. Needs the PYLOROS_READ_TOKEN CI secret

- [ ] 1.1 (phase-4b 2.7) Extend the Pyloros contract tests to the `/mcp` resource and dynamic client registration; verify the contract job passes against the pinned Pyloros image
- [x] 1.2 (phase-5 7.3) Run Playwright flows: create a webhook and see a delivery in the log; upload a hook, test it, bind it and see an upload rejected with its reason; a second browser sees a rename live
- [x] 1.3 (phase-6 7.3) Run Playwright flows: pin a file and see the CID; archive with the cost dialog; publish a folder to the Rustdrive target and load the site on the sites domain without app cookies; unpublish it

## 2. Needs a person with desktop clients

- [ ] 2.1 (phase-4a 2.10) Document the S3 endpoint, bucket mapping and supported operations in `docs/s3.md`; verify the documented rclone config mounts the compose stack
- [ ] 2.2 (phase-4a 3.6) Write the manual client checklist (Finder, Explorer, davfs2, rclone) in `docs/webdav.md`, with mount instructions; verify it by running the checklist once against compose and recording the result in the PR

## 3. Nightly CI

- [x] 3.1 (phase-5 4.5) Fuzz host-function argument decoding (cargo-fuzz, 10 min in nightly CI); verify no panics
