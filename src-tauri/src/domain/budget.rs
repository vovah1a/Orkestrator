//! Accounting for one task, including its active attempts and delegations.
use super::types::{AppError, Control, UnknownUsage};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub struct ReservationRequest {
    pub limit: Option<u64>,
    pub control: Control,
    pub unknown_usage: UnknownUsage,
    /// Supplied by the trusted adapter only if it enforces the bound.
    pub upper_bound: Option<u64>,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Reservation(pub(crate) u64);
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct UsageDelta {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cache: Option<u64>,
}
#[derive(Default, Serialize, Deserialize)]
pub struct BudgetLedger {
    #[serde(with = "decimal")]
    known: u128,
    #[serde(with = "decimal")]
    uncertain_charge: u128,
    incomplete: bool,
    unbounded_history: bool,
    bound_violated: bool,
    sequence: u64,
    active: BTreeMap<u64, Option<u64>>,
}
mod decimal {
    use serde::{Deserialize, Deserializer, Serializer};
    pub(super) fn serialize<S: Serializer>(value: &u128, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&value.to_string())
    }
    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u128, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}
fn error(code: &str, text: &str) -> AppError {
    AppError::new(code, "tokenBudget", text)
}
fn overflow() -> AppError {
    error("budget_overflow", "Переполнение счётчика расхода")
}
impl BudgetLedger {
    pub fn known(&self) -> u128 {
        self.known
    }
    pub fn reserve(&mut self, req: ReservationRequest) -> Result<Reservation, AppError> {
        if self.bound_violated {
            return Err(error(
                "budget_guarantee",
                "Исполнитель превысил гарантированную границу",
            ));
        }
        if self.incomplete && matches!(req.unknown_usage, UnknownUsage::Stop) {
            return Err(error(
                "unknown_usage",
                "Расход предыдущей попытки известен не полностью",
            ));
        }
        let strict = matches!(req.control, Control::Strict);
        let charge = if strict {
            Some(req.upper_bound.ok_or_else(|| {
                error(
                    "unbounded_usage",
                    "Нет доказанного верхнего предела расхода",
                )
            })?)
        } else {
            None
        };
        if let Some(limit) = req.limit {
            let limit = u128::from(limit);
            if self.known >= limit {
                return Err(error("budget_exhausted", "Бюджет задачи исчерпан"));
            }
            if let Some(charge) = charge {
                if self.unbounded_history || self.active.values().any(Option::is_none) {
                    return Err(error(
                        "unbounded_usage",
                        "Предыдущий расход не имеет верхней границы",
                    ));
                }
                let remaining = limit
                    .saturating_sub(self.known)
                    .saturating_sub(self.uncertain_charge);
                let pending = self
                    .active
                    .values()
                    .flatten()
                    .map(|v| u128::from(*v))
                    .sum::<u128>();
                if pending + u128::from(charge) > remaining {
                    return Err(error("budget_reserved", "Недостаточно свободного бюджета"));
                }
            }
        }
        if !strict && self.active.values().any(Option::is_some) {
            return Err(error(
                "strict_reservation",
                "Активна строгая резервация бюджета",
            ));
        }
        self.sequence = self.sequence.checked_add(1).ok_or_else(overflow)?;
        self.active.insert(self.sequence, charge);
        Ok(Reservation(self.sequence))
    }
    pub fn settle(&mut self, r: Reservation, usage: UsageDelta) -> Result<(), AppError> {
        let bound = *self.active.get(&r.0).ok_or_else(|| {
            error(
                "unknown_reservation",
                "Резервация уже закрыта или отсутствует",
            )
        })?;
        let usage = super::usage::normalized(usage);
        let observed = u128::from(usage.input.unwrap_or(0)) + u128::from(usage.output.unwrap_or(0));
        let partial = usage.input.is_none() || usage.output.is_none();
        let known = self.known.checked_add(observed).ok_or_else(overflow)?;
        if partial {
            match bound {
                None => self.unbounded_history = true,
                Some(max) => {
                    self.uncertain_charge = self
                        .uncertain_charge
                        .checked_add(u128::from(max).saturating_sub(observed))
                        .ok_or_else(overflow)?
                }
            }
            self.incomplete = true;
        }
        self.bound_violated |= bound.is_some_and(|n| observed > u128::from(n));
        self.known = known;
        self.active.remove(&r.0);
        Ok(())
    }
}
