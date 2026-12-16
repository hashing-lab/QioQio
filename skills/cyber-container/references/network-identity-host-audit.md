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
