{{/*
The registrable-domain check (task 4.3; phase-6 C16 does the same at the sites role's startup):
published sites must not share a registrable domain with the app, or a site's scripts could set
cookies for, and read responses as a same-site peer of, the app. Registrable domains come from
the bundled public suffix list (files/public_suffix_list.dat, recorded in docs/ops/helm.md).
*/}}

{{/* The bundled list as a set of rules. */}}
{{- define "rustdrive.pslRules" -}}
{{- $rules := dict -}}
{{- range $line := splitList "\n" (.Files.Get "files/public_suffix_list.dat") -}}
{{- $rule := trim $line -}}
{{- if and $rule (not (hasPrefix "//" $rule)) -}}
{{- $_ := set $rules $rule true -}}
{{- end -}}
{{- end -}}
{{- toJson $rules -}}
{{- end -}}

{{/* A host without scheme, port, trailing dot or case. */}}
{{- define "rustdrive.normalHost" -}}
{{- regexReplaceAll ":[0-9]+$" (lower (trimSuffix "." .)) "" -}}
{{- end -}}

{{/* The registrable domain (public suffix plus one label) of a host; a host that is itself a
public suffix is returned whole. Input: dict "host" h "rules" r.
Scans suffixes from the longest: the first one an exception, exact or wildcard rule matches is
the prevailing rule (an exception's public suffix is its parent); no match means the TLD. */}}
{{- define "rustdrive.registrableDomain" -}}
{{- $labels := splitList "." (include "rustdrive.normalHost" .host) -}}
{{- $n := len $labels -}}
{{- $suffixAt := sub $n 1 -}}
{{- $found := false -}}
{{- range $i := until $n -}}
{{- if not $found -}}
{{- $suffix := join "." (slice $labels $i) -}}
{{- $parent := join "." (slice $labels (add1 $i)) -}}
{{- if hasKey $.rules (printf "!%s" $suffix) -}}
{{- $suffixAt = add1 $i -}}
{{- $found = true -}}
{{- else if or (hasKey $.rules $suffix) (and $parent (hasKey $.rules (printf "*.%s" $parent))) -}}
{{- $suffixAt = $i -}}
{{- $found = true -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- join "." (slice $labels (max 0 (sub $suffixAt 1))) -}}
{{- end -}}

{{/* Every app-side host: hosts.app, hosts.s3 and the hosts of the public URLs in `config`
(the settings phase-6 C16 compares at startup). Fails on a URL without a host, which the
comparison would otherwise skip. JSON list. */}}
{{- define "rustdrive.appHosts" -}}
{{- $c := .Values.config -}}
{{- $hosts := compact (list .Values.hosts.app .Values.hosts.s3) -}}
{{- $urls := compact (list
  (dig "links" "public_base_url" "" $c)
  (dig "file_requests" "public_base_url" "" $c)
  (dig "identity" "resource_url" "" $c)
  (dig "mcp" "resource_url" "" $c)) -}}
{{- $urls = concat $urls (dig "api" "cors_allowed_origins" list $c) -}}
{{- range $url := $urls -}}
{{- $host := (urlParse $url).host -}}
{{- if not $host -}}
{{- fail (printf "public URL %q in config has no host: write it as an absolute URL (https://host), so the sites domain check can compare it" $url) -}}
{{- end -}}
{{- $hosts = append $hosts $host -}}
{{- end -}}
{{- toJson $hosts -}}
{{- end -}}

{{/* Fails rendering when hosts.sites shares a registrable domain with an app-side host, and
when the sites role is enabled without hosts.sites. */}}
{{- define "rustdrive.checkSitesDomain" -}}
{{- $sites := .Values.hosts.sites -}}
{{- if and .Values.roles.sites.enabled (not $sites) -}}
{{- fail "roles.sites.enabled needs hosts.sites, the domain sites are published under" -}}
{{- end -}}
{{- if $sites -}}
{{- $rules := include "rustdrive.pslRules" . | fromJson -}}
{{- $sitesDomain := include "rustdrive.registrableDomain" (dict "host" $sites "rules" $rules) -}}
{{- range $host := include "rustdrive.appHosts" . | fromJsonArray -}}
{{- $appDomain := include "rustdrive.registrableDomain" (dict "host" $host "rules" $rules) -}}
{{- if eq $appDomain $sitesDomain -}}
{{- fail (printf "hosts.sites %q must be a different registrable domain from %q (both are under %q): the sites domain must not share a registrable domain with the app" $sites $host $sitesDomain) -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- end -}}
