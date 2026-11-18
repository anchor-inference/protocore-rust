// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/providers/chain.py @ 5e0f073.
//!
//! A concrete `IProviderChain` over an ordered list of rungs. Two parts:
//!
//! - [`ChainState`]: the cursor, the built providers and the record of what
//!   was ruled out, with the walk of `advance` as explicit steps
//!   ([`ChainState::begin`], [`Walk`]), so a host that awaits its own
//!   factories (the binding) drives the same walk;
//! - [`ListProviderChain`]: the chain for a Rust host, over
//!   [`LlmProvider`]s and async factories, implementing [`ProviderChain`].
//!
//! The check-and-advance is one transition: `advance` holds an async lock
//! for its whole walk (the reference's `asyncio.Lock`), so two failures
//! arriving together cannot both decide from the same position.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::exec::lock::{Level, LevelLock};
use crate::ports::drive::CallCx;
use crate::ports::llm::{LlmProvider, ProviderChain};
use crate::ports::{PortError, PortFuture};

/// What a rung declares: its label, its model, whether its provider is
/// already built, and its own limits (`None` is unknown).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RungSpec {
    /// The rung's label.
    pub name: String,
    /// Its model.
    pub model: String,
    /// Whether its provider is built already, rather than made on first use.
    pub built: bool,
    /// The model's context window, when known.
    pub context_window: Option<i64>,
    /// The model's output limit, when known.
    pub max_output_tokens: Option<i64>,
}

/// Why a chain or a rung was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ChainError {
    /// The rung named here carries both a provider and a factory, or neither.
    #[error("chain rung {0} needs exactly one of provider and factory")]
    RungSource(String),
    /// The chain has no rung.
    #[error("a provider chain needs at least one rung")]
    Empty,
    #[error(
        "the first rung must carry a built provider: current() is synchronous and the run asks for it before any advance"
    )]
    /// The first rung has no built provider.
    FirstUnbuilt,
}

impl ChainError {
    /// `ChainRung.__post_init__`: `name_repr` is `repr(name)`.
    pub fn check_rung(name_repr: &str, has_provider: bool, has_factory: bool) -> Result<(), Self> {
        if has_provider == has_factory {
            Err(ChainError::RungSource(name_repr.to_owned()))
        } else {
            Ok(())
        }
    }
}

/// `_window`: the smaller of the rung's own and the discovered window, a
/// zero or unknown one left out.
pub fn rung_window(own: Option<i64>, discovered: Option<i64>) -> Option<i64> {
    [own, discovered]
        .into_iter()
        .flatten()
        .filter(|w| *w != 0)
        .min()
}

/// `_unusable` once its inputs are read: why the rung cannot serve now.
pub fn unusable(
    resting: Option<String>,
    window: Option<i64>,
    prompt_tokens: i64,
    max_output_tokens: Option<i64>,
) -> Option<String> {
    if let Some(resting) = resting.filter(|r| !r.is_empty()) {
        return Some(resting);
    }
    let window = window.filter(|w| *w != 0)?;
    let reply = max_output_tokens.unwrap_or(0);
    if prompt_tokens != 0 && prompt_tokens.saturating_add(reply) > window {
        return Some(format!(
            "context window {window} cannot hold the prompt ({prompt_tokens} tokens) and the reply ({reply})"
        ));
    }
    None
}

/// `could not be built: {exc}`.
pub fn build_failure(exception: &str) -> String {
    format!("could not be built: {exception}")
}

/// The cursor of a chain over providers of type `P`.
pub struct ChainState<P> {
    rungs: Vec<RungSpec>,
    providers: HashMap<usize, P>,
    index: usize,
    ruled_out: Vec<(String, String)>,
}

/// One walk of `advance`: the next candidate and what was skipped so far.
#[derive(Clone, Debug)]
pub struct Walk {
    reason: String,
    candidate: usize,
    skipped: Vec<(String, String)>,
}

impl Walk {
    /// The rung to judge next, or `None` when the chain is exhausted (the
    /// walk then records nothing).
    pub fn candidate<P>(&self, state: &ChainState<P>) -> Option<usize> {
        (self.candidate < state.rungs.len()).then_some(self.candidate)
    }

    /// The candidate cannot serve: record why and move to the next.
    pub fn skip<P>(&mut self, state: &ChainState<P>, why: String) {
        self.skipped
            .push((state.rungs[self.candidate].name.clone(), why));
        self.candidate += 1;
    }

    /// The candidate serves from now on, with `provider` (the rung's own
    /// when `None` and the rung was built).
    pub fn land<P>(self, state: &mut ChainState<P>, provider: P) {
        let from = state.rungs[state.index].name.clone();
        state.providers.insert(self.candidate, provider);
        state.ruled_out.push((from, self.reason));
        state.ruled_out.extend(self.skipped);
        state.index = self.candidate;
    }
}

impl<P> ChainState<P> {
    /// `ListProviderChain.__init__`'s checks; `first` is the first rung's
    /// built provider.
    pub fn new(rungs: Vec<RungSpec>, first: Option<P>) -> Result<Self, ChainError> {
        if rungs.is_empty() {
            return Err(ChainError::Empty);
        }
        let Some(first) = first.filter(|_| rungs[0].built) else {
            return Err(ChainError::FirstUnbuilt);
        };
        Ok(Self {
            rungs,
            providers: HashMap::from([(0, first)]),
            index: 0,
            ruled_out: Vec::new(),
        })
    }

    /// The chain's rungs, in order.
    pub fn rungs(&self) -> &[RungSpec] {
        &self.rungs
    }

    /// The index of the rung in use.
    pub fn position(&self) -> usize {
        self.index
    }

    /// The provider serving now.
    pub fn current_ref(&self) -> &P {
        &self.providers[&self.index]
    }

    /// The model of the rung in use.
    pub fn current_model_name(&self) -> &str {
        &self.rungs[self.index].model
    }

    /// The `(name, model)` of every rung tried so far, in order.
    pub fn attempted(&self) -> Vec<(String, String)> {
        self.ruled_out.clone()
    }

    /// Start a walk of `advance(reason=...)` from the rung serving now.
    pub fn begin(&self, reason: &str) -> Walk {
        Walk {
            reason: reason.to_owned(),
            candidate: self.index + 1,
            skipped: Vec::new(),
        }
    }
}

impl<P: Clone> ChainState<P> {
    /// The provider of the rung in use.
    pub fn current(&self) -> P {
        self.current_ref().clone()
    }
}

/// Builds a rung's provider when the run first reaches it; the error is the
/// text of what it raised.
pub type ProviderFactory = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<Arc<dyn LlmProvider>, String>> + Send>>
        + Send
        + Sync,
>;

/// How a Rust host gets a rung's provider.
#[derive(Clone)]
#[non_exhaustive]
pub enum RungSource {
    /// A provider already built.
    Built(Arc<dyn LlmProvider>),
    /// A factory that builds the provider when the chain reaches the rung.
    Factory(ProviderFactory),
}

/// `ChainRung` for a Rust host.
#[derive(Clone)]
#[non_exhaustive]
pub struct ChainRung {
    /// The rung's label.
    pub name: String,
    /// Its model.
    pub model: String,
    /// Its provider, or how to build it.
    pub source: RungSource,
    /// The model's context window, when known.
    pub context_window: Option<i64>,
    /// The model's output limit, when known.
    pub max_output_tokens: Option<i64>,
}

impl ChainRung {
    fn spec(&self) -> RungSpec {
        RungSpec {
            name: self.name.clone(),
            model: self.model.clone(),
            built: matches!(self.source, RungSource::Built(_)),
            context_window: self.context_window,
            max_output_tokens: self.max_output_tokens,
        }
    }
}

/// `RestingCheck`: why a fallback should not be tried now.
pub type RestingCheck = Arc<dyn Fn(&ChainRung) -> Option<String> + Send + Sync>;
/// `WindowLookup`: a rung's window as discovered since it was configured.
pub type WindowLookup = Arc<dyn Fn(&ChainRung) -> Option<i64> + Send + Sync>;
/// The size of the prompt the run is carrying; 0 is unknown.
pub type PromptSize = Arc<dyn Fn() -> i64 + Send + Sync>;

/// `ListProviderChain` for a Rust host.
pub struct ListProviderChain {
    rungs: Vec<ChainRung>,
    state: LevelLock<ChainState<Arc<dyn LlmProvider>>>,
    prompt_tokens: LevelLock<Option<PromptSize>>,
    resting: Option<RestingCheck>,
    window_of: Option<WindowLookup>,
    /// The reference's `asyncio.Lock` around the walk: a turnstile, not a
    /// lock on data. It guards no value (the cursor is in `state`, a
    /// `LevelLock` taken only in synchronous closures) and it is held across
    /// the factory's await, as the reference holds its lock, so that two
    /// failures cannot both walk from one position.
    advance_turn: tokio::sync::Semaphore,
}

impl ListProviderChain {
    /// A chain of `rungs`, refused when it is empty or its first rung is not built.
    pub fn new(
        rungs: Vec<ChainRung>,
        prompt_tokens: Option<PromptSize>,
        resting: Option<RestingCheck>,
        window_of: Option<WindowLookup>,
    ) -> Result<Self, ChainError> {
        let first = rungs.first().and_then(|rung| match &rung.source {
            RungSource::Built(provider) => Some(provider.clone()),
            RungSource::Factory(_) => None,
        });
        let state = ChainState::new(rungs.iter().map(ChainRung::spec).collect(), first)?;
        Ok(Self {
            rungs,
            state: LevelLock::new(Level::Cell, state),
            prompt_tokens: LevelLock::new(Level::Cell, prompt_tokens),
            resting,
            window_of,
            advance_turn: tokio::sync::Semaphore::new(1),
        })
    }

    /// `bind_prompt_size`.
    pub fn bind_prompt_size(&self, prompt_tokens: PromptSize) {
        self.prompt_tokens.with(|slot| *slot = Some(prompt_tokens));
    }

    /// The index of the rung serving now.
    pub fn position(&self) -> usize {
        self.state.with(|state| state.position())
    }

    /// Every rung, in preference order.
    pub fn rungs(&self) -> &[ChainRung] {
        &self.rungs
    }

    /// The model of the rung serving now.
    pub fn model_name(&self) -> String {
        self.state
            .with(|state| state.current_model_name().to_owned())
    }

    /// What was ruled out so far.
    pub fn ruled_out(&self) -> Vec<(String, String)> {
        self.state.with(|state| state.attempted())
    }

    fn prompt_size(&self) -> i64 {
        let read = self.prompt_tokens.with(|slot| slot.clone());
        read.map_or(0, |read| read())
    }

    fn unusable(&self, rung: &ChainRung) -> Option<String> {
        let resting = self.resting.as_ref().and_then(|check| check(rung));
        if resting.as_deref().is_some_and(|r| !r.is_empty()) {
            return resting;
        }
        let discovered = self.window_of.as_ref().and_then(|lookup| lookup(rung));
        let window = rung_window(rung.context_window, discovered);
        window?;
        unusable(None, window, self.prompt_size(), rung.max_output_tokens)
    }

    /// `advance(reason=...)`.
    pub async fn advance_to(&self, reason: &str) -> bool {
        let Ok(_turn) = self.advance_turn.acquire().await else {
            unreachable!("the turnstile is never closed")
        };
        let mut walk = self.state.with(|state| state.begin(reason));
        loop {
            let Some(candidate) = self.state.with(|state| walk.candidate(state)) else {
                return false;
            };
            let rung = &self.rungs[candidate];
            if let Some(why) = self.unusable(rung) {
                self.state.with(|state| walk.skip(state, why));
                continue;
            }
            let provider = match &rung.source {
                RungSource::Built(provider) => provider.clone(),
                RungSource::Factory(factory) => match factory().await {
                    Ok(provider) => provider,
                    Err(error) => {
                        tracing::warn!(
                            "provider chain rung {} could not be built: {error}",
                            rung.name
                        );
                        self.state
                            .with(|state| walk.skip(state, build_failure(&error)));
                        continue;
                    }
                },
            };
            self.state.with(|state| walk.land(state, provider));
            return true;
        }
    }
}

impl ProviderChain for ListProviderChain {
    fn current(&self, _cx: &CallCx) -> Result<Arc<dyn LlmProvider>, PortError> {
        Ok(self.state.with(|state| state.current()))
    }

    fn current_model_name(&self, _cx: &CallCx) -> Result<String, PortError> {
        Ok(self
            .state
            .with(|state| state.current_model_name().to_owned()))
    }

    fn advance<'a>(&'a self, _cx: &CallCx, reason: &str) -> PortFuture<'a, bool> {
        let reason = reason.to_owned();
        crate::ports::native(async move { Ok(self.advance_to(&reason).await) })
    }

    fn attempted(&self, _cx: &CallCx) -> Result<Vec<(String, String)>, PortError> {
        Ok(self.state.with(|state| state.attempted()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str, built: bool, window: Option<i64>) -> RungSpec {
        RungSpec {
            name: name.into(),
            model: format!("model-{name}"),
            built,
            context_window: window,
            max_output_tokens: Some(100),
        }
    }

    #[test]
    fn a_walk_records_the_rung_left_and_every_rung_skipped() {
        let mut state = ChainState::new(
            vec![
                spec("a", true, None),
                spec("b", true, None),
                spec("c", true, None),
            ],
            Some(0u8),
        )
        .unwrap();
        let mut walk = state.begin("stalled");
        assert_eq!(walk.candidate(&state), Some(1));
        walk.skip(&state, "resting".into());
        assert_eq!(walk.candidate(&state), Some(2));
        walk.land(&mut state, 2);
        assert_eq!(state.position(), 2);
        assert_eq!(state.current(), 2);
        assert_eq!(
            state.attempted(),
            [
                ("a".into(), "stalled".into()),
                ("b".into(), "resting".into())
            ]
        );
        assert_eq!(state.begin("again").candidate(&state), None);
    }

    #[test]
    fn a_chain_needs_a_built_first_rung() {
        assert_eq!(
            ChainState::<u8>::new(vec![], None).err(),
            Some(ChainError::Empty)
        );
        assert_eq!(
            ChainState::new(vec![spec("a", false, None)], Some(0u8)).err(),
            Some(ChainError::FirstUnbuilt)
        );
    }

    #[test]
    fn a_window_too_small_rules_a_rung_out() {
        assert_eq!(rung_window(Some(8000), Some(4000)), Some(4000));
        assert_eq!(rung_window(Some(0), None), None);
        assert_eq!(
            unusable(None, Some(1000), 950, Some(100)).as_deref(),
            Some("context window 1000 cannot hold the prompt (950 tokens) and the reply (100)")
        );
        assert_eq!(unusable(None, Some(1000), 0, Some(100)), None);
        assert_eq!(
            unusable(Some("cooling".into()), None, 0, None).as_deref(),
            Some("cooling")
        );
    }

    #[tokio::test]
    async fn a_rung_that_fails_to_build_is_ruled_out_and_the_walk_goes_on() {
        use crate::tests_support::adapters::InMemoryLLMProvider;
        let built = |name: &str| ChainRung {
            name: name.into(),
            model: format!("model-{name}"),
            source: RungSource::Built(Arc::new(InMemoryLLMProvider::new())),
            context_window: None,
            max_output_tokens: None,
        };
        let failing: ProviderFactory = Arc::new(|| Box::pin(async { Err("no key".to_owned()) }));
        let mut broken = built("b");
        broken.source = RungSource::Factory(failing);
        let chain =
            ListProviderChain::new(vec![built("a"), broken, built("c")], None, None, None).unwrap();
        assert!(chain.advance_to("stalled").await);
        assert_eq!(chain.position(), 2);
        assert_eq!(chain.model_name(), "model-c");
        assert_eq!(
            chain.ruled_out(),
            [
                ("a".into(), "stalled".into()),
                ("b".into(), "could not be built: no key".into())
            ]
        );
        assert!(!chain.advance_to("again").await);
        assert_eq!(chain.ruled_out().len(), 2);
    }

    #[tokio::test]
    async fn an_advance_dropped_while_a_factory_waits_frees_the_turn() {
        use crate::tests_support::adapters::InMemoryLLMProvider;
        let built = |name: &str| ChainRung {
            name: name.into(),
            model: format!("model-{name}"),
            source: RungSource::Built(Arc::new(InMemoryLLMProvider::new())),
            context_window: None,
            max_output_tokens: None,
        };
        // The factory never finishes: the walk waits in it with the turn held.
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = calls.clone();
        let stuck: ProviderFactory = Arc::new(move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(std::future::pending())
        });
        let mut slow = built("b");
        slow.source = RungSource::Factory(stuck);
        let chain =
            ListProviderChain::new(vec![built("a"), slow, built("c")], None, None, None).unwrap();
        {
            let first = chain.advance_to("stalled");
            tokio::pin!(first);
            // Poll it into the factory, then drop it there: a cancellation.
            assert!(futures::poll!(first.as_mut()).is_pending());
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert_eq!(chain.advance_turn.available_permits(), 0);
            assert_eq!(
                crate::exec::lock::locks_held(),
                0,
                "no native lock is held across the factory"
            );
        }
        // The turn was released with the dropped walk; nothing was recorded.
        assert_eq!(chain.position(), 0);
        assert!(chain.ruled_out().is_empty());
        let second = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            futures::poll!(Box::pin(chain.advance_to("again")))
        })
        .await
        .expect("the second advance is not stuck behind the first");
        // It took the turn and reached the factory again (one blocked on the
        // turn would never call it), and was dropped in turn.
        assert!(second.is_pending());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(chain.advance_turn.available_permits(), 1);
    }
}
