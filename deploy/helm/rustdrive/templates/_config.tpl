{{/*
Configuration rendering (decision S15): non-secret settings become RUSTDRIVE_<SECTION>__<KEY>
variables in a ConfigMap, secret settings are mounted from Secrets and named by
RUSTDRIVE_<SETTING>_FILE. The config loader (crates/bin/rustdrive/src/config.rs) reads both.
*/}}

{{/* Settings that hold secrets: SECRET_KEYS of config.rs plus the phase-6 and phase-7 secrets
and the two key files. Each is passed as `<setting>_file`. */}}
{{- define "rustdrive.secretSettings" -}}
{{- toJson (list
  "database.url" "database.audit_url" "database.replica_url" "database.catalog.url"
  "blob.secret_access_key" "api.signing_key" "identity.introspection_client_secret"
  "kms.vault_token" "kms.local_key" "authz.pyloros.client_secret" "hooks.token"
  "ipfs.cluster_token" "arweave.wallet" "observability.sentry_dsn") -}}
{{- end -}}

{{/* The secret settings each role mounts (least privilege). Every role but hooks reaches the
database, the blob store and the KMS; the request roles also sign page tokens, verify bearer
tokens and query the authorization graph; the sites role (phase-6 C16) serves public content
and needs no identity, authorization or signing secret; the worker alone writes the audit chain
(database.audit_url), pins to IPFS Cluster and signs with the Arweave wallet (phase-6 C11). The
hooks pods get hooks.token only, which the roles that call hooks get too (rustdrive.roleSecrets). */}}
{{- define "rustdrive.roleSecretSettings" -}}
{{- $base := list "database.url" "database.replica_url" "database.catalog.url" "blob.secret_access_key"
  "kms.vault_token" "kms.local_key" "observability.sentry_dsn" -}}
{{- $request := concat $base (list
  "api.signing_key" "identity.introspection_client_secret" "authz.pyloros.client_secret") -}}
{{- $worker := concat $base (list
  "authz.pyloros.client_secret" "database.audit_url" "ipfs.cluster_token" "arweave.wallet") -}}
{{- toJson (dict
  "api" $request "s3" $request "dav" $request "mcp" $request
  "sites" $base "worker" $worker "hooks" (list "hooks.token")) -}}
{{- end -}}

{{/* Settings the chart derives from roles, ports and hosts; `config` may not set them. */}}
{{- define "rustdrive.chartSettings" -}}
{{- toJson (list
  "api.listen" "s3.listen" "dav.listen" "mcp.listen" "sites.listen" "hooks.listen"
  "observability.metrics_addr" "sites.domain" "hooks.endpoint") -}}
{{- end -}}

{{/* "true" when the dotted setting is present in the map. Input: dict "map" m "setting" s. */}}
{{- define "rustdrive.hasSetting" -}}
{{- $path := splitList "." .setting -}}
{{- $node := .map -}}
{{- range $segment := initial $path -}}
{{- if and (kindIs "map" $node) (hasKey $node $segment) -}}
{{- $node = get $node $segment -}}
{{- else -}}
{{- $node = dict -}}
{{- end -}}
{{- end -}}
{{- if and (kindIs "map" $node) (hasKey $node (last $path)) -}}true{{- end -}}
{{- end -}}

{{/* Fails rendering on a secret or chart-owned setting in `config`, a key no environment
variable can name, a bad `secrets` entry, or the hooks role without its token. configmap.yaml
calls it once per render. The secret and chart-owned checks compare exact names: checkKeys
first refuses any key that is not lower case, because the loader lower-cases variable names
and `config.database.URL` would otherwise reach database.url. */}}
{{- define "rustdrive.validateConfig" -}}
{{- include "rustdrive.checkKeys" .Values.config -}}
{{- $known := include "rustdrive.secretSettings" . | fromJsonArray -}}
{{- range $setting := $known -}}
{{- range $form := list $setting (printf "%s_file" $setting) -}}
{{- if include "rustdrive.hasSetting" (dict "map" $.Values.config "setting" $form) -}}
{{- fail (printf "config.%s holds a secret: reference a Secret under secrets.%s instead" $form $setting) -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- range $setting := include "rustdrive.chartSettings" . | fromJsonArray -}}
{{- if include "rustdrive.hasSetting" (dict "map" $.Values.config "setting" $setting) -}}
{{- fail (printf "config.%s is set by the chart (from roles.*.port, ports.metrics, hosts.sites or roles.hooks); remove it" $setting) -}}
{{- end -}}
{{- end -}}
{{- range $setting, $ref := .Values.secrets -}}
{{- if not (has $setting $known) -}}
{{- fail (printf "secrets.%s is not a secret setting; known: %s" $setting (join ", " $known)) -}}
{{- end -}}
{{- if not (and (kindIs "map" $ref) $ref.secretName $ref.key) -}}
{{- fail (printf "secrets.%s needs secretName and key" $setting) -}}
{{- end -}}
{{- end -}}
{{- if and .Values.roles.hooks.enabled (not (hasKey .Values.secrets "hooks.token")) -}}
{{- fail "roles.hooks.enabled needs secrets.hooks.token: the hooks pods and their callers refuse to start without it" -}}
{{- end -}}
{{- end -}}

{{/* Fails on a key that is not lower case (settings are snake_case, and the loader would
lower-case it past the secret checks) or has a dot, which a variable name cannot carry. */}}
{{- define "rustdrive.checkKeys" -}}
{{- range $key, $value := . -}}
{{- if ne $key (lower $key) -}}
{{- fail (printf "config key %q is not lower case: settings are snake_case, as in the TOML file" $key) -}}
{{- end -}}
{{- if contains "." $key -}}
{{- fail (printf "config key %q contains a dot and cannot be an environment variable; put that setting in configToml" $key) -}}
{{- end -}}
{{- if kindIs "map" $value -}}
{{- include "rustdrive.checkKeys" $value -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/* The settings the chart derives, as a nested map in JSON. */}}
{{- define "rustdrive.derivedConfig" -}}
{{- $r := .Values.roles -}}
{{- $any := "0.0.0.0" -}}
{{- $cfg := dict
  "api" (dict "listen" (printf "%s:%v" $any $r.api.port))
  "s3" (dict "listen" (printf "%s:%v" $any $r.s3.port))
  "dav" (dict "listen" (printf "%s:%v" $any $r.dav.port))
  "mcp" (dict "listen" (printf "%s:%v" $any $r.mcp.port))
  "hooks" (dict "listen" (printf "%s:%v" $any $r.hooks.port))
  "observability" (dict "metrics_addr" (printf "%s:%v" $any .Values.ports.metrics)) -}}
{{- /* The sites section exists from phase 6 on: render it only when it is used. */ -}}
{{- $sites := dict -}}
{{- if .Values.hosts.sites -}}
{{- $_ := set $sites "domain" .Values.hosts.sites -}}
{{- end -}}
{{- if $r.sites.enabled -}}
{{- $_ := set $sites "listen" (printf "%s:%v" $any $r.sites.port) -}}
{{- end -}}
{{- if $sites -}}
{{- $_ := set $cfg "sites" $sites -}}
{{- end -}}
{{- toJson $cfg -}}
{{- end -}}

{{/* RUSTDRIVE_* variables of a nested settings map, one `NAME: "value"` line each.
Input: dict "prefix" p "sep" s "map" m. Lists become JSON; null leaves a setting unset. */}}
{{- define "rustdrive.flatten" -}}
{{- range $key, $value := .map }}
{{- $name := printf "%s%s%s" $.prefix $.sep (upper $key) }}
{{- if kindIs "map" $value }}
{{- include "rustdrive.flatten" (dict "prefix" $name "sep" "__" "map" $value) }}
{{- else if kindIs "slice" $value }}
{{ $name }}: {{ toJson $value | quote }}
{{- else if kindIs "float64" $value }}
{{ $name }}: {{ (eq $value (floor $value)) | ternary (int64 $value | toString) (toString $value) | quote }}
{{- else if not (kindIs "invalid" $value) }}
{{ $name }}: {{ toString $value | quote }}
{{- end }}
{{- end }}
{{- end -}}

{{/* The ConfigMap's data: user settings plus the derived ones. */}}
{{- define "rustdrive.configData" -}}
{{- $cfg := mergeOverwrite (deepCopy .Values.config) (include "rustdrive.derivedConfig" . | fromJson) -}}
{{- include "rustdrive.flatten" (dict "prefix" "RUSTDRIVE" "sep" "_" "map" $cfg) }}
{{- if .Values.configToml }}
RUSTDRIVE_CONFIG: "/etc/rustdrive/rustdrive.toml"
{{- end }}
{{- end -}}

{{/* The secrets one role mounts, as JSON {setting: ref}: the configured secrets its
rustdrive.roleSecretSettings entry names, plus hooks.token for a role that calls hooks while
the hooks role is enabled. Input: dict "root" $ "role" <name>. */}}
{{- define "rustdrive.roleSecrets" -}}
{{- $allowed := get (include "rustdrive.roleSecretSettings" . | fromJson) .role -}}
{{- $hooks := .root.Values.roles.hooks -}}
{{- if and $hooks.enabled (has .role $hooks.networkPolicy.callers) -}}
{{- $allowed = append $allowed "hooks.token" -}}
{{- end -}}
{{- $out := dict -}}
{{- range $setting, $ref := .root.Values.secrets -}}
{{- if has $setting $allowed }}{{ $_ := set $out $setting $ref }}{{ end -}}
{{- end -}}
{{- toJson $out -}}
{{- end -}}

{{/* RUSTDRIVE_<SETTING>_FILE variable name of a secret setting. */}}
{{- define "rustdrive.secretEnvName" -}}
{{- printf "RUSTDRIVE_%s_FILE" (. | replace "." "__" | upper) -}}
{{- end -}}

{{- define "rustdrive.secretsDir" -}}/var/run/secrets/rustdrive{{- end -}}

{{/* env entries naming the secret files of a {setting: ref} map. */}}
{{- define "rustdrive.secretEnv" -}}
{{- range $setting, $_ := . }}
- name: {{ include "rustdrive.secretEnvName" $setting }}
  value: {{ printf "%s/%s" (include "rustdrive.secretsDir" $) $setting | quote }}
{{- end }}
{{- end -}}

{{/* The projected volume of a {setting: ref} map of secrets, or nothing. */}}
{{- define "rustdrive.secretVolume" -}}
{{- if . }}
- name: secrets
  projected:
    defaultMode: 0440
    sources:
    {{- range $setting, $ref := . }}
      - secret:
          name: {{ $ref.secretName }}
          items:
            - key: {{ $ref.key }}
              path: {{ $setting }}
    {{- end }}
{{- end }}
{{- end -}}

{{/* The volume mount of the secrets volume, when there is one. */}}
{{- define "rustdrive.secretMount" -}}
{{- if . }}
- name: secrets
  mountPath: {{ include "rustdrive.secretsDir" . }}
  readOnly: true
{{- end }}
{{- end -}}
