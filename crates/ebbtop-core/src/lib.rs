//! Shared data path for EbbTop clients: wire decode, connection loop, history.
pub mod client;
pub mod history;
pub mod pairing;
pub mod redact;
pub mod update;
pub mod view;
pub mod wire;

// The spike-observation read path (#137): the typed reply and its control
// plane request. Re-exported so a renderer can depend on the shape without
// reaching into the wire module for it.
pub use wire::{
    SPIKE_OBSERVATIONS_SCHEMA, SpikeBounds, SpikeCoverage, SpikeIdentity, SpikeObservations,
    SpikeRecord, SpikeReply, decode_spike_observations, encode_spike_observations_request,
};
