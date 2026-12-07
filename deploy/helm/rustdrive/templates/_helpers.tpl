{{/* Names, labels and the image reference. */}}

{{- define "rustdrive.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "rustdrive.fullname" -}}
{{- if .Values.fullnameOverride -}}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" -}}
{{- else if contains (include "rustdrive.name" .) .Release.Name -}}
{{- .Release.Name | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name (include "rustdrive.name" .) | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}

{{/* The name of one role's objects. Input: dict "root" $ "role" <name>. */}}
{{- define "rustdrive.roleName" -}}
{{- printf "%s-%s" (include "rustdrive.fullname" .root | trunc 56 | trimSuffix "-") .role -}}
{{- end -}}

{{- define "rustdrive.serviceAccountName" -}}
{{- if .Values.serviceAccount.create -}}
{{- default (include "rustdrive.fullname" .) .Values.serviceAccount.name -}}
{{- else -}}
{{- default "default" .Values.serviceAccount.name -}}
{{- end -}}
{{- end -}}

{{- define "rustdrive.labels" -}}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" }}
app.kubernetes.io/name: {{ include "rustdrive.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
app.kubernetes.io/part-of: rustdrive
{{- end -}}

{{/* Selector labels of one role. Input: dict "root" $ "role" <name>. */}}
{{- define "rustdrive.selectorLabels" -}}
app.kubernetes.io/name: {{ include "rustdrive.name" .root }}
app.kubernetes.io/instance: {{ .root.Release.Name }}
app.kubernetes.io/component: {{ .role }}
{{- end -}}

{{/* All labels of one role's objects. Input: dict "root" $ "role" <name>. */}}
{{- define "rustdrive.roleLabels" -}}
{{ include "rustdrive.labels" .root }}
app.kubernetes.io/component: {{ .role }}
{{- end -}}

{{- define "rustdrive.image" -}}
{{- $tag := default .Chart.AppVersion .Values.image.tag -}}
{{- if .Values.image.digest -}}
{{- printf "%s:%s@%s" .Values.image.repository $tag .Values.image.digest -}}
{{- else -}}
{{- printf "%s:%s" .Values.image.repository $tag -}}
{{- end -}}
{{- end -}}

{{/* The enabled roles, as a JSON list of names in a fixed order. */}}
{{- define "rustdrive.enabledRoles" -}}
{{- $enabled := list -}}
{{- range $role := list "api" "s3" "dav" "mcp" "sites" "worker" "hooks" -}}
{{- if (get $.Values.roles $role).enabled -}}
{{- $enabled = append $enabled $role -}}
{{- end -}}
{{- end -}}
{{- toJson $enabled -}}
{{- end -}}

{{/* Seconds a pod gets to stop: preStop sleep + readiness grace + drain + 10 s of margin. */}}
{{- define "rustdrive.terminationGrace" -}}
{{- $grace := int (include "rustdrive.readinessGrace" .) -}}
{{- $drain := int (dig "shutdown" "drain_seconds" 30 .Values.config) -}}
{{- add $grace $grace $drain 10 -}}
{{- end -}}

{{- define "rustdrive.readinessGrace" -}}
{{- dig "shutdown" "readiness_grace_seconds" 5 .Values.config -}}
{{- end -}}
