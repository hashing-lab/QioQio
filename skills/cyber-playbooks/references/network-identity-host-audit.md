# Internal Network, Identity Trust Boundary & Host Persistence Audit Checklists

Strictly defensive/audit-oriented checklists for assessing network segmentation, cloud-native/directory identity trust boundaries, and host persistence baselines in authorized environments.

## 1. Internal Segmentation & Cross-Subnet Reachability Audit
- **Multi-homed asset inventory**: Enumerate hosts with multiple NICs/IPs and map each interface to its security zone; flag dual-homed hosts bridging distinct zones (e.g., office + production) as high risk.
- **Routing & forwarding switches**: Verify IP forwarding (`net.ipv4.ip_forward` / Windows routing services) is disabled on non-gateway hosts.
- **Firewall ACL minimization**: Confirm cross-subnet rules carry owner, port scope, and expiry; remove `any-any`, overly broad CIDR allows, and zero-hit stale rules; compare policy matrices against actual east-west NetFlow / firewall logs.
- **Bastion convergence & forwarding review**: Centralize admin access through MFA-gated, logged bastions; audit SSH `AllowTcpForwarding`/`GatewayPorts`, Windows `netsh portproxy`, unexpected long-lived sockets/listeners, and internal HTTP/SOCKS/reverse proxies (auth, destination allowlists, logging, deny admin subnets).
- **Cloud metadata protection**: Enforce IMDSv2 (token-required) with tight hop limits and block `169.254.169.254` from untrusted containers/apps via network policy.
- **Reachability troubleshooting pitfalls**:
  - **Policy routing (`ip rule`)**: Inspecting only the main routing table misses policy-based routing tables — check `ip rule` and all tables before concluding isolation or unreachability.
  - **Asymmetric routing**: Divergent outbound/return paths cause stateful firewalls to drop packets intermittently — capture on both endpoints simultaneously to confirm.
  - **Split DNS & proxy bypass**: Mismatches across split DNS, `/etc/hosts`, PAC, and `NO_PROXY` cause "IP works, domain fails" or policy bypass — always log resolved IP and actual egress path.

## 2. Cloud-Native & Directory Identity Least-Privilege Boundaries
- **Container & Kubernetes least privilege**:
  - `capabilities.drop: ["ALL"]`, `runAsNonRoot: true`, `allowPrivilegeEscalation: false`, `readOnlyRootFilesystem: true`, `RuntimeDefault` Seccomp/AppArmor; avoid `privileged`, `CAP_SYS_ADMIN`, host namespaces (`hostNetwork`/`hostPID`/`hostIPC`), runtime socket mounts, and sensitive `hostPath`.
  - Default `automountServiceAccountToken: false`; use audience-bound, short-lived projected tokens; separate per-workload ServiceAccounts instead of `default`.
  - Audit RBAC (`kubectl auth can-i --list`) for `*` wildcards and high-impact verbs/resources (`secrets`, `pods/exec`, `bind`, `escalate`, `impersonate`), preferring namespace-scoped `RoleBinding`.
- **Directory / AD trust boundary & credential hygiene**:
  - **Privileged groups & tiering**: Audit nested members of high-privilege groups (`Domain Admins`, `Enterprise Admins`, `Administrators`, `Backup Operators`); enforce Tier 0 (DC/CA) / Tier 1 (servers) / Tier 2 (workstations) separation plus unique per-host local admin credentials (LAPS).
  - **Service accounts & SPNs**: Keep service accounts out of privileged groups and non-interactive (prefer gMSA); require strong random passwords and AES-only (disable RC4) on SPN accounts; monitor anomalous service-ticket spikes (`4769`).
  - **Delegation, ACLs & GPOs**: Eliminate unconstrained delegation, audit constrained/RBCD objects, protect sensitive accounts (`Protected Users` / non-delegatable), review `GenericAll`/`WriteDACL`/`WriteOwner` ACEs on domain root/OU/`AdminSDHolder`/GPOs, and clean legacy scripts/credentials in SYSVOL.
  - **Enterprise PKI / AD CS**: Audit Client-Auth certificate templates for `ENROLLEE_SUPPLIES_SUBJECT` (arbitrary SAN), EKU scope, manager approval, `Enroll`/`AutoEnroll`/write ACLs, CA admin rights, web enrollment endpoints, and CRL/OCSP health.
  - **Cross-host secret reuse & exposure**: Inventory reused local admin/root passwords and SSH keys; scan repos, configs, CI vars, and image layers (`gitleaks`/`trufflehog`); audit `systemd` `Environment=`, container env vars, and process cmdlines — move runtime secrets to Vault/KMS and rotate before history cleanup.
  - **Key directory telemetry**: Monitor events `4662`, `4738`, `5136`, `4769`, `4886`/`4887` in SIEM with real-time alerts on privilege changes.

## 3. Host & Service Persistence Risk Detection (Blue-Team Baseline)
- **Linux autostart & hooks**:
  - `systemd`: Audit `/etc/systemd/system/`, `/usr/lib/systemd/system/`, user units, `ExecStart` targets, and `.timer` units against package manifests.
  - `cron`/`at`: Audit `/etc/crontab`, `/etc/cron.*`, `/var/spool/cron/`, and `at` queues for unowned scripts or temp-directory targets.
  - SSH & shell hooks: Audit all `authorized_keys` (incl. root/service accounts), `AuthorizedKeysFile` in `sshd_config`, `/etc/profile*`, `~/.bashrc`, `~/.profile`, `/etc/ld.so.preload`, and PAM modules.
- **Windows autostart & event subscriptions**:
  - Audit `Run`/`RunOnce` keys, Startup folders, Winlogon keys, and service `ImagePath` (diff via Sysinternals Autoruns exports).
  - Audit Scheduled Tasks (action path, trigger, run-as principal) and WMI permanent event subscriptions (`EventFilter`, `EventConsumer`, `FilterToConsumerBinding`).
- **Verification & detection loop**:
  - **Foothold ownership verification**: Before treating shell or RCE output as remote target execution, verify `hostname`, interface IPs (`ip -4 addr`), and `/etc/hosts` differ from the local runner container.
  - **Untrusted target repository hygiene**: Inspect `.git/hooks`, `Makefile`, `package.json`, and module top-level code BEFORE running `git checkout`, `make`, `npm install`, or `python3 -c "import ..."` on untrusted downloaded repos.
  - Diff against per-role golden baselines (autostarts, listeners, local accounts, packages, `sudoers`); enforce offline-hashed FIM (`AIDE`/`Wazuh`/`Tripwire`/EDR).
  - Verify binary signatures and package integrity (`rpm -Va`, `debsums`), prioritizing unsigned or user-writable-path autostarts; monitor process trees (Sysmon/`auditd`/eBPF) for web/DB/Office spawning shells, and audit UID-0 / local-admin / `sudoers` changes against IAM before isolating, preserving evidence, restoring baseline, and codifying detection rules.

## 4. Multi-Container Application & Data-Plane Trust Boundaries
- **Database & cache privilege and isolation boundaries**:
  - **Role & schema least privilege**: Verify application DB accounts cannot act as superusers, modify roles/schemas outside their assigned database, or cross tenant/service boundaries on shared database instances.
  - **File-read/write & host-interaction restrictions**: Check whether DB and cache engines restrict server-side file read/write and host-command capabilities (e.g., `secure_file_priv`, `LOAD DATA`, `COPY ... PROGRAM`, Redis `CONFIG`/`MODULE`/`SAVE` admin commands) and bind strictly to authenticated internal networks.
  - **Extensions, FDWs & cross-host links**: Audit installed extensions, foreign data wrappers (FDW), linked servers, and replication/federation roles to confirm outbound connections and credential forwarding are explicitly allowlisted.
  - **Exposed session & job stores in caches**: Verify Redis/Memcached instances enforce per-service ACLs/authentication and logical isolation so untrusted services cannot inspect or alter session state, one-time tokens, rate-limit counters, or queued job entries.
- **Asynchronous worker, message-queue & shared-storage boundaries**:
  - **Queue & broker authentication**: Confirm brokers (RabbitMQ/AMQP, Redis queues, Kafka, NATS) require authentication, TLS, and per-vhost/topic publish-consume ACLs rather than trusting unauthenticated internal publishers.
  - **Strict schema vs unsafe deserialization on background jobs**: Audit background workers (Celery, Sidekiq, Bull, custom queue consumers) to verify payloads are parsed with strict typed schemas (JSON/Protobuf) rather than native polymorphic deserialization, and confirm worker privileges are minimized relative to message producers.
  - **Shared volume & object-store write permissions**: Audit shared Docker/K8s mounts (`volumes`, RWX PVCs) and internal S3/MinIO buckets for least-privilege read/write scoping so writable staging paths cannot overwrite executable scripts, templates, configs, or symlink targets read by higher-privilege containers.
  - **Internal Git, CI/CD & registry webhook/artifact integrity**: Check webhook HMAC signature validation, branch/tag protections, build-runner isolation, and container/package registry push ACLs so untrusted commits, webhook calls, or artifacts cannot trigger privileged pipeline execution or supply-chain substitution.
- **Service-to-service authentication & reverse-proxy trust boundaries**:
  - **mTLS client-certificate scoping**: Verify mTLS checks client-certificate identity (`SAN`/`CN` allowlist, pinned issuing CA, expiry/revocation), not merely possession of any CA-signed certificate; confirm internal service tokens are scoped per caller.
  - **Internal JWT/HMAC key isolation**: Verify signing keys are not reused across unrelated microservices, non-production tiers, or lower-trust frontends, and confirm internal receivers validate expected `iss`, `aud`, and scopes on every request.
  - **Edge-stripped identity & routing headers**: Confirm edge reverse proxies unconditionally strip and overwrite client-supplied identity and forwarding headers (`X-Forwarded-User`, `X-Forwarded-Email`, `X-Forwarded-Groups`, `X-Auth-Request-*`, `X-Forwarded-Host`, `X-Real-IP`), and verify upstreams cannot be reached directly around the authenticating proxy.
  - **Internal virtual-host & upstream routing**: Audit proxy `upstream`/`proxy_pass` and `server_name`/vhost rules (including default catch-all servers and path prefixes) to verify internal or admin virtual hosts are isolated to private listeners and unreachable via `Host`-header manipulation on public ports.
  - **Secrets-manager & KV store scoping**: Audit Vault, Consul, etcd, Nacos, and Spring Cloud Config endpoints for authentication, prefix/namespace ACL enforcement, short-lived leases, and least-privilege read policies so one compromised container cannot enumerate sibling-service secrets or cluster configuration.
