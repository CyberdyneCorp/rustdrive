//! `/v1/admin/ai` (change `ai-metadata-pipeline`, AI2): what the organization's administrator is
//! shown before consenting to AI processing, giving that consent and withdrawing it.
//! `rustdrive:admin` and `drive.admin.ai`; each change is audited (`ai.consent_changed`). The
//! use cases are in `rustdrive_application::usecases::ai`.
//!
//! While the operator has the feature off both answer 404 `ai_off`, except that a consent can
//! always be withdrawn.

use rustdrive_api_types::insights::{
    AdminAi as AdminAiDto, AiConsent, AiConsentState, AiProviderNotice, AiUsageDay, PutAdminAi,
};
use rustdrive_application::AppError;
use rustdrive_application::ports::AiDailyUsage;
use rustdrive_application::usecases::ai::{self as uc, AiStatus};
use rustdrive_domain::{self as domain, AiProvider, AiProviderId, ConsentState, NoticeHash};

use super::prelude::*;
use crate::auth::AdminAi;

/// Get the AI provider's notice, the organization's consent and its use.
///
/// 404 `ai_off` while the operator has the feature off.
#[utoipa::path(
    get,
    path = "/v1/admin/ai",
    tag = "admin",
    operation_id = "getAdminAi",
    responses(
        (status = 200, description = "The notice, the consent and the last 30 days of use", body = AdminAiDto),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn get_admin_ai(
    RequireScope { ctx, services, .. }: RequireScope<Admin, AdminAi>,
) -> ApiResult<Json<AdminAiDto>> {
    let status = uc::status(&services, &ctx).await?;
    if status.provider.is_none() {
        return Err(AppError::ai_off().into());
    }
    Ok(Json(to_dto(status)))
}

/// Consent to AI processing for the organization, or withdraw the consent.
///
/// To consent, send back `providerId` and `noticeSha256` as `GET /v1/admin/ai` showed them: 409
/// `conflict` when the operator changed either since, so nobody consents to a notice they did
/// not read. From then on people with write access may ask for a file's insights; nothing is
/// sent on its own.
///
/// Withdrawing stops everything at once and hides all insights, which are then deleted. It also
/// works while the operator has the feature off, when consenting answers 404 `ai_off`.
#[utoipa::path(
    put,
    path = "/v1/admin/ai",
    tag = "admin",
    operation_id = "putAdminAi",
    request_body = PutAdminAi,
    responses(
        (status = 200, description = "Where the consent stands now", body = AdminAiDto),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn put_admin_ai(
    RequireScope { ctx, services, .. }: RequireScope<Admin, AdminAi>,
    ApiJson(body): ApiJson<PutAdminAi>,
) -> ApiResult<Json<AdminAiDto>> {
    let status = if body.enabled {
        uc::give_consent(&services, &ctx, &shown(&body)?).await?
    } else {
        uc::withdraw_consent(&services, &ctx).await?
    };
    if status.provider.is_none() && status.consent.is_none() {
        return Err(AppError::ai_off().into());
    }
    Ok(Json(to_dto(status)))
}

/// The provider and notice the administrator read.
fn shown(body: &PutAdminAi) -> Result<AiProvider, AppError> {
    let (Some(id), Some(notice)) = (&body.provider_id, &body.notice_sha256) else {
        return Err(AppError::invalid(
            "consenting needs `providerId` and `noticeSha256`, as `GET /v1/admin/ai` shows them",
        ));
    };
    let id = AiProviderId::parse(id).map_err(|_| AppError::invalid("invalid `providerId`"))?;
    let notice = NoticeHash::from_hex(notice)
        .ok_or_else(|| AppError::invalid("`noticeSha256` must be 64 hexadecimal digits"))?;
    Ok(AiProvider { id, notice })
}

fn to_dto(status: AiStatus) -> AdminAiDto {
    let state = state(&status);
    let provider = status.provider.map(|provider| AiProviderNotice {
        id: provider.id.as_str().to_owned(),
        notice: status.notice,
        notice_sha256: provider.notice.to_string(),
        encrypted_transport: status.encrypted_transport,
    });
    AdminAiDto {
        state,
        provider,
        consent: status.consent.map(consent_dto),
        daily_files: status.daily_files,
        usage: status.usage.into_iter().map(usage_dto).collect(),
    }
}

/// Without a provider, which only the answer to a withdrawal has, there is nothing in force.
fn state(status: &AiStatus) -> AiConsentState {
    match (status.state, &status.consent) {
        (Some(ConsentState::InForce), _) => AiConsentState::InForce,
        (Some(ConsentState::Lapsed), _) => AiConsentState::Lapsed,
        (Some(ConsentState::Withdrawn), _) | (None, Some(_)) => AiConsentState::Withdrawn,
        (None, None) => AiConsentState::None,
    }
}

fn consent_dto(consent: domain::AiConsent) -> AiConsent {
    let (withdrawn_by, withdrawn_at) = consent.withdrawn.map(|w| (w.by, w.at)).unzip();
    AiConsent {
        provider_id: consent.provider.id.as_str().to_owned(),
        notice_sha256: consent.provider.notice.to_string(),
        given_by: consent.given_by.as_str().to_owned(),
        given_at: consent.given_at,
        withdrawn_by: withdrawn_by.map(|by| by.as_str().to_owned()),
        withdrawn_at,
    }
}

fn usage_dto(day: AiDailyUsage) -> AiUsageDay {
    AiUsageDay {
        day: day.day.to_string(),
        files: day.files,
        input_tokens: day.tokens.input,
        output_tokens: day.tokens.output,
    }
}
