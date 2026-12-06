use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{
    DeliveryId, DeliveryState, EventSeq, TenantId, Timestamp, WebhookAttempt, WebhookDelivery,
    WebhookId,
};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::WebhookDeliveryRepo;
use crate::ports::page::{Page, PageRequest};
use crate::ports::webhook_delivery_repo::DeliveryLogEntry;

#[derive(Debug, Clone, Default)]
pub struct WebhookDeliveryTable {
    pub deliveries: BTreeMap<(TenantId, DeliveryId), WebhookDelivery>,
    pub attempts: Vec<WebhookAttempt>,
    /// `webhook_dispatch_state.after_seq`.
    pub dispatch_position: Option<EventSeq>,
}

impl WebhookDeliveryTable {
    /// The cascade of a deleted subscription.
    pub(super) fn remove_subscription(&mut self, tenant: TenantId, id: WebhookId) {
        let gone: Vec<DeliveryId> = self
            .deliveries
            .values()
            .filter(|d| d.tenant == tenant && d.subscription == id)
            .map(|d| d.id)
            .collect();
        self.deliveries
            .retain(|_, d| !(d.tenant == tenant && d.subscription == id));
        self.attempts
            .retain(|a| !(a.tenant == tenant && gone.contains(&a.delivery)));
    }
}

#[async_trait]
impl WebhookDeliveryRepo for FakeTx {
    async fn insert_new(&mut self, delivery: &WebhookDelivery) -> Result<bool, AppError> {
        let table = &mut self.state().webhook_deliveries.deliveries;
        let taken = table.values().any(|d| {
            (d.tenant, d.subscription, d.event_seq, d.generation)
                == (
                    delivery.tenant,
                    delivery.subscription,
                    delivery.event_seq,
                    delivery.generation,
                )
        });
        if !taken {
            table.insert((delivery.tenant, delivery.id), delivery.clone());
        }
        Ok(!taken)
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: DeliveryId,
    ) -> Result<Option<WebhookDelivery>, AppError> {
        let table = &self.state().webhook_deliveries.deliveries;
        Ok(table.get(&(tenant, id)).cloned())
    }

    async fn update(&mut self, delivery: &WebhookDelivery) -> Result<(), AppError> {
        let table = &mut self.state().webhook_deliveries.deliveries;
        table.insert((delivery.tenant, delivery.id), delivery.clone());
        Ok(())
    }

    async fn record_attempt(&mut self, attempt: &WebhookAttempt) -> Result<(), AppError> {
        self.state()
            .webhook_deliveries
            .attempts
            .push(attempt.clone());
        Ok(())
    }

    async fn log(
        &mut self,
        tenant: TenantId,
        subscription: WebhookId,
        page: &PageRequest,
    ) -> Result<Page<DeliveryLogEntry>, AppError> {
        let table = &self.state().webhook_deliveries;
        let mut entries = Vec::new();
        for delivery in table
            .deliveries
            .values()
            .filter(|d| d.tenant == tenant && d.subscription == subscription)
        {
            let attempts: Vec<&WebhookAttempt> = table
                .attempts
                .iter()
                .filter(|a| a.tenant == tenant && a.delivery == delivery.id)
                .collect();
            if attempts.is_empty() {
                entries.push(entry(delivery, None, delivery.created_at));
            }
            for attempt in attempts {
                entries.push(entry(delivery, Some(attempt), attempt.at));
            }
        }
        entries.sort_by_key(|e| std::cmp::Reverse(e.0));
        Ok(paginate(
            entries.into_iter().map(|(_, e)| e).collect(),
            page,
        ))
    }

    async fn abandon_open(
        &mut self,
        tenant: TenantId,
        subscription: WebhookId,
    ) -> Result<u64, AppError> {
        let mut abandoned = 0;
        for delivery in self.state().webhook_deliveries.deliveries.values_mut() {
            let open = delivery.tenant == tenant
                && delivery.subscription == subscription
                && delivery.state == DeliveryState::Pending;
            if open {
                delivery.state = DeliveryState::Abandoned;
                delivery.next_attempt_at = None;
                abandoned += 1;
            }
        }
        Ok(abandoned)
    }

    async fn has_failing(
        &mut self,
        tenant: TenantId,
        subscription: WebhookId,
        except: DeliveryId,
    ) -> Result<bool, AppError> {
        let table = &self.state().webhook_deliveries.deliveries;
        Ok(table.values().any(|d| {
            d.tenant == tenant
                && d.subscription == subscription
                && d.id != except
                && d.state == DeliveryState::Pending
                && d.attempts > 0
        }))
    }

    async fn delete_before(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError> {
        let table = &mut self.state().webhook_deliveries;
        let old: Vec<(TenantId, DeliveryId)> = table
            .deliveries
            .values()
            .filter(|d| d.created_at < before)
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .map(|d| (d.tenant, d.id))
            .collect();
        for key in &old {
            table.deliveries.remove(key);
        }
        table
            .attempts
            .retain(|a| !old.contains(&(a.tenant, a.delivery)));
        Ok(old.len() as u64)
    }

    async fn dispatch_position(&mut self) -> Result<Option<EventSeq>, AppError> {
        Ok(self.state().webhook_deliveries.dispatch_position)
    }

    async fn set_dispatch_position(&mut self, after: EventSeq) -> Result<(), AppError> {
        self.state().webhook_deliveries.dispatch_position = Some(after);
        Ok(())
    }
}

/// A log entry with the time it sorts by (newest first), ties by delivery then attempt.
fn entry(
    delivery: &WebhookDelivery,
    attempt: Option<&WebhookAttempt>,
    at: Timestamp,
) -> ((Timestamp, DeliveryId, u32), DeliveryLogEntry) {
    let number = attempt.map_or(0, |a| a.number);
    (
        (at, delivery.id, number),
        DeliveryLogEntry {
            delivery: delivery.clone(),
            attempt: attempt.cloned(),
        },
    )
}
