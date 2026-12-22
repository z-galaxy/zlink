//! Tests for the error types of methods, and the errors in the descriptions of interfaces.

use futures_util::{Stream, stream};
use serde::Serialize;
use zlink::{
    Reply, ReplyError, introspect,
    service::{Infallible, Interface},
    test_utils::mock_socket::MockSocket,
    varlink_service,
};

#[test]
fn infallible_has_no_errors_to_list() {
    let description = <Pinger as Interface<MockSocket>>::DESCRIPTION;

    assert_eq!(description.errors().count(), 0);
}

#[test]
fn description_leaves_errors_of_other_interfaces_out() {
    let description = <Janitor as Interface<MockSocket>>::DESCRIPTION;

    assert_eq!(description.errors().count(), 0);
}

#[test]
fn description_lists_errors_of_all_types() {
    let description = <Library as Interface<MockSocket>>::DESCRIPTION;

    let errors = description
        .errors()
        .map(|error| {
            let fields = error.fields().map(|field| field.name().as_str());
            (error.name().as_str(), fields.collect::<Vec<_>>())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        errors,
        [
            ("NotFound", vec!["title"]),
            ("AlreadyLent", vec![]),
            ("Closed", vec![]),
            ("Interrupted", vec![]),
        ]
    );
}

struct Pinger;

#[zlink::interface("org.example.pinger")]
impl Pinger {
    async fn ping(&self) -> Result<(), Infallible> {
        Ok(())
    }
}

/// An interface that only returns the errors of others.
struct Janitor;

#[zlink::interface("org.example.janitor")]
impl Janitor {
    #[zlink(more)]
    async fn sweep(
        &self,
        _more: bool,
    ) -> impl Stream<Item = Result<Reply<Book>, varlink_service::Error<'static>>> + Unpin {
        stream::iter([Err(varlink_service::Error::PermissionDenied)])
    }

    async fn shelve(&self) -> Result<(), CatalogError> {
        Err(CatalogError::Outdated)
    }
}

struct Library;

#[zlink::interface("org.example.library")]
impl Library {
    async fn audit(&self) -> Result<(), AuditError> {
        Err(varlink_service::Error::PermissionDenied.into())
    }

    async fn lend(&self, title: String) -> Result<(), LendError> {
        if title.is_empty() {
            return Err(LendError::NotFound { title });
        }

        Err(LendError::AlreadyLent)
    }

    async fn renew(&self, title: String) -> Result<(), LendError> {
        Err(LendError::NotFound { title })
    }

    async fn give_back(&self, title: String) -> Result<(), GiveBackError> {
        if title.is_empty() {
            return Err(GiveBackError::NotFound { title });
        }

        Err(GiveBackError::Closed)
    }

    #[zlink(more)]
    async fn watch(
        &self,
        _more: bool,
    ) -> impl Stream<Item = Result<Reply<Book>, varlink_service::Error<'static>>> + Unpin {
        stream::iter([Err(varlink_service::Error::PermissionDenied)])
    }

    #[zlink(more)]
    async fn list(
        &self,
        _more: bool,
    ) -> impl Stream<Item = Result<Reply<Book>, ListError>> + Unpin {
        stream::iter([Err(ListError::Interrupted)])
    }
}

#[derive(Debug, Serialize, introspect::Type)]
struct Book {
    title: String,
}

/// The error type of an interface that none of the services here has.
#[derive(Debug, ReplyError, introspect::ReplyError)]
#[zlink(interface = "org.example.catalog")]
enum CatalogError {
    Outdated,
}

/// An error type without any errors of the interface.
#[derive(Debug, ReplyError, introspect::ReplyError)]
#[zlink(interface = "org.example.library")]
enum AuditError {
    #[zlink(varlink_service)]
    Service(varlink_service::Error<'static>),
}

#[derive(Debug, ReplyError, introspect::ReplyError)]
#[zlink(interface = "org.example.library")]
enum LendError {
    NotFound { title: String },
    AlreadyLent,
}

/// An error type with an error that [`LendError`] defines too.
#[derive(Debug, ReplyError, introspect::ReplyError)]
#[zlink(interface = "org.example.library")]
enum GiveBackError {
    NotFound { title: String },
    Closed,
}

/// The error type of the items of a stream.
#[derive(Debug, ReplyError, introspect::ReplyError)]
#[zlink(interface = "org.example.library")]
enum ListError {
    Interrupted,
}
