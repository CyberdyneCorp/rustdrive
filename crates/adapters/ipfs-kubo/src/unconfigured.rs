//! The `IpfsPort` of a node whose configuration enables IPFS but names no endpoint: an api
//! node (only workers need `ipfs.rpc_url`, decision C26). IPFS stays enabled, so the pin
//! routes accept requests and enqueue jobs, but every call to the node itself answers
//! `unavailable`.

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::blob_store::{ByteRange, ByteStream};
use rustdrive_application::ports::kms::KeyMaterial;
use rustdrive_application::ports::{
    AddOptions, DirectoryEntry, IpfsKey, IpfsNodeInfo, IpfsPinStatus, IpfsPort,
};
use rustdrive_application::publishing::CiphertextStream;
use rustdrive_domain::{Cid, IpnsName};

/// IPFS enabled without an endpoint on this node.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoIpfsEndpoint;

fn unavailable() -> AppError {
    AppError::unavailable("this node has no IPFS endpoint (ipfs.rpc_url); workers reach IPFS")
}

#[async_trait]
impl IpfsPort for NoIpfsEndpoint {
    async fn add(&self, _content: CiphertextStream, _options: AddOptions) -> Result<Cid, AppError> {
        Err(unavailable())
    }

    async fn add_directory(&self, _entries: Vec<DirectoryEntry>) -> Result<Cid, AppError> {
        Err(unavailable())
    }

    async fn pin(&self, _cid: &Cid) -> Result<(), AppError> {
        Err(unavailable())
    }

    async fn unpin(&self, _cid: &Cid) -> Result<(), AppError> {
        Err(unavailable())
    }

    async fn pin_status(&self, _cid: &Cid) -> Result<IpfsPinStatus, AppError> {
        Err(unavailable())
    }

    async fn cat_range(&self, _cid: &Cid, _range: ByteRange) -> Result<ByteStream, AppError> {
        Err(unavailable())
    }

    async fn import_key(&self, _name: &str, _key: &KeyMaterial) -> Result<IpnsName, AppError> {
        Err(unavailable())
    }

    async fn remove_key(&self, _name: &str) -> Result<(), AppError> {
        Err(unavailable())
    }

    async fn list_keys(&self) -> Result<Vec<IpfsKey>, AppError> {
        Err(unavailable())
    }

    async fn name_publish(
        &self,
        _key: &str,
        _cid: &Cid,
        _lifetime: Duration,
    ) -> Result<IpnsName, AppError> {
        Err(unavailable())
    }

    async fn readiness(&self) -> Result<IpfsNodeInfo, AppError> {
        Err(unavailable())
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_application::ErrorCode;

    use super::*;

    #[tokio::test]
    async fn every_call_is_unavailable() {
        let port = NoIpfsEndpoint;
        assert_eq!(
            port.readiness().await.unwrap_err().code(),
            ErrorCode::Unavailable
        );
        assert_eq!(
            port.list_keys().await.unwrap_err().code(),
            ErrorCode::Unavailable
        );
    }
}
