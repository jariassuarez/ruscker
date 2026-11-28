pub mod image;
pub mod link;
pub mod network;
pub mod node;
pub mod tls;
pub mod volume;

use tonic::Status;

use crate::domain::error::DomainError;

/// Map a typed `DomainError` to its corresponding `tonic::Status` per Spec 0007.
pub fn map_domain_error(err: DomainError) -> Status {
    let message = err.to_string();
    match err {
        DomainError::InvalidConfig(_) => Status::invalid_argument(message),
        DomainError::NotFound(_) => Status::not_found(message),
        DomainError::AlreadyExists(_) => Status::already_exists(message),
        DomainError::InvalidState(_) => Status::failed_precondition(message),
        DomainError::PermissionDenied(_) => Status::permission_denied(message),
        DomainError::System(_) => Status::internal(message),
    }
}

#[cfg(test)]
mod tests {
    use tonic::Code;

    use super::map_domain_error;
    use crate::domain::error::DomainError;

    #[test]
    fn maps_all_domain_errors_to_spec_grpc_codes() {
        let cases = [
            (
                DomainError::InvalidConfig("bad hostname".into()),
                Code::InvalidArgument,
            ),
            (DomainError::NotFound("node-1".into()), Code::NotFound),
            (
                DomainError::AlreadyExists("node-1".into()),
                Code::AlreadyExists,
            ),
            (
                DomainError::InvalidState("node stopped".into()),
                Code::FailedPrecondition,
            ),
            (
                DomainError::PermissionDenied("CAP_SYS_ADMIN required".into()),
                Code::PermissionDenied,
            ),
            (DomainError::System("mount failed".into()), Code::Internal),
        ];

        for (err, expected_code) in cases {
            let expected_msg = err.to_string();
            let status = map_domain_error(err);
            assert_eq!(status.code(), expected_code);
            assert_eq!(status.message(), expected_msg);
        }
    }
}
