//! Drives and shared-drive membership (`/v1/drives`).

use reqwest::Method;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::drives::{
    CreateDriveRequest, Drive, DriveList, DriveMember, DriveMemberList, PutDriveMemberRequest,
    UpdateDriveRequest,
};
use uuid::Uuid;

use crate::client::{Client, idempotency_key};
use crate::error::Result;

fn drive_path(drive_id: Uuid, rest: &[&str]) -> Vec<String> {
    let mut segments = vec!["v1".to_owned(), "drives".to_owned(), drive_id.to_string()];
    segments.extend(rest.iter().map(|s| (*s).to_owned()));
    segments
}

impl Client {
    /// `GET /v1/drives` (`listDrives`): the drives the caller can read.
    pub async fn list_drives(&self, query: &PageQuery) -> Result<DriveList> {
        self.json(self.request(Method::GET, &["v1", "drives"]).query(query))
            .await
    }

    /// `POST /v1/drives` (`createDrive`): create a shared drive.
    pub async fn create_drive(
        &self,
        request: &CreateDriveRequest,
        idempotency: Option<&str>,
    ) -> Result<Drive> {
        let builder = self.request(Method::POST, &["v1", "drives"]).json(request);
        self.json(idempotency_key(builder, idempotency)).await
    }

    /// `GET /v1/drives/{driveId}` (`getDrive`).
    pub async fn get_drive(&self, drive_id: Uuid) -> Result<Drive> {
        self.json(self.request(Method::GET, &drive_path(drive_id, &[])))
            .await
    }

    /// `PATCH /v1/drives/{driveId}` (`updateDrive`): rename a shared drive.
    pub async fn update_drive(
        &self,
        drive_id: Uuid,
        request: &UpdateDriveRequest,
    ) -> Result<Drive> {
        let builder = self
            .request(Method::PATCH, &drive_path(drive_id, &[]))
            .json(request);
        self.json(builder).await
    }

    /// `GET /v1/drives/{driveId}/members` (`listDriveMembers`).
    pub async fn list_drive_members(
        &self,
        drive_id: Uuid,
        query: &PageQuery,
    ) -> Result<DriveMemberList> {
        let builder = self
            .request(Method::GET, &drive_path(drive_id, &["members"]))
            .query(query);
        self.json(builder).await
    }

    /// `PUT /v1/drives/{driveId}/members/{subject}` (`putDriveMember`): add a member or change
    /// their role.
    pub async fn put_drive_member(
        &self,
        drive_id: Uuid,
        subject: &str,
        request: &PutDriveMemberRequest,
    ) -> Result<DriveMember> {
        let builder = self
            .request(Method::PUT, &drive_path(drive_id, &["members", subject]))
            .json(request);
        self.json(builder).await
    }

    /// `DELETE /v1/drives/{driveId}/members/{subject}` (`removeDriveMember`).
    pub async fn remove_drive_member(&self, drive_id: Uuid, subject: &str) -> Result<()> {
        let builder = self.request(Method::DELETE, &drive_path(drive_id, &["members", subject]));
        self.empty(builder).await.map(drop)
    }
}
