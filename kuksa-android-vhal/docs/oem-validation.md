# OEM integration validation gate

This checklist defines evidence for an OEM integration review. Passing vxvhal CI or
publishing a release does not establish vehicle-level safety, Android compatibility,
or production readiness. The integrating organization selects the target, applicable
requirements, acceptance thresholds, test environment, and authorized reviewers.

## Identify the integration

Record the test date, responsible owner, hardware and architecture, deployment topology,
and exact versions and immutable identifiers for:

- vxvhal release, source commit, build configuration, executable and image digests;
- AAOS build fingerprint, Android VHAL interface and gRPC proxy revisions;
- Databroker version and image digest, VSS model version, and mapping file digest;
- configuration, network policy, authentication setup, and actuator provider revision.

For example, use `git rev-parse HEAD` for a Git checkout and `sha256sum` for local
artifacts and the mapping. Store build provenance, dependency inventory or SBOM, and
the signed release evidence according to the integration's release process. Never
include tokens, private keys, or passwords in the evidence.

## Execute and record

For each check record the environment, exact command or procedure, test inputs,
observed output, pass/fail decision, evidence location, and reviewer. Record skipped
checks and their rationale explicitly; a skipped check is not a pass.

1. Run the applicable Android VHAL VTS and CTS suites on the target integration. Record
   Android build, suite versions, selected modules, results, failures, exclusions and
   any deviations from the supported property and interface scope. Use the suite
   instructions for that Android build rather than assuming one command fits all builds.
2. Exercise every property and area claimed by the integration: configuration, read,
   subscription, conversion, status and supported write paths. Confirm actuator effects
   and reject invalid, unauthorized, out-of-range and unsupported requests. Test against
   the actual provider and hardware or document where a simulator is used.
3. Measure end-to-end latency, update delivery, CPU, memory and resource usage on
   representative hardware under normal and sustained workloads. Define workload,
   sampling duration, acceptable thresholds and failure criteria before testing. Include
   concurrent batches, repeated writes to one signal, and behavior on request timeouts.
4. Exercise broker and provider loss, restart and recovery, network interruption, delayed
   updates, and clock changes. Record CarService-visible availability, timestamps,
   stale-data behavior, recovery time and unexpected actuator effects. A silent signal has
   no freshness timeout in vxvhal; assess and mitigate it in the integration.
5. Review the AAOS-facing unauthenticated gRPC listener and network isolation, broker
   TLS and authorization, token issuance, storage, rotation and revocation, least privilege,
   logging and operational recovery. Test the actual deployed controls and denied paths.
6. Check the release artifact, source commit, SBOM/dependency results, licenses,
   provenance, reproducible build evidence where required, vulnerability handling and
   documented limitations. Confirm the deployed artifact matches the reviewed digest.

## Sign-off record

List each requirement and evidence location, its owner, result, outstanding findings,
waivers with expiry and approver, and the specific integration scope approved. Obtain
the organization's engineering, security, safety and release approvals as applicable.
Reassess when an input, deployment, mapping or requirement changes. This document does
not assert that any of these checks have been run or approved.
