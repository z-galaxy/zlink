//! Tests for the error types of methods, and the errors in the descriptions of interfaces.

use futures_util::{Stream, stream};
use serde::{Deserialize, Serialize};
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
    assert_eq!(description.custom_types().count(), 0);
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
            ("AlreadyLent", vec!["loan"]),
            ("Overdue", vec!["reminder"]),
            ("Closed", vec![]),
            ("Interrupted", vec!["cause"]),
        ]
    );

    // The types that the parameters of the errors use are part of the description too.
    let types = description.custom_types().map(|ty| ty.name().as_str());
    assert_eq!(types.collect::<Vec<_>>(), ["Loan", "Cause"]);
}

#[test]
fn error_type_can_be_spelled_differently() {
    let description = <Clerk as Interface<MockSocket>>::DESCRIPTION;

    let errors = description.errors().map(|error| error.name().as_str());
    assert_eq!(errors.collect::<Vec<_>>(), ["NotFound", "Closed"]);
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
        Err(CatalogError::Outdated {
            edition: Edition { year: 1984 },
        })
    }
}

/// An interface whose methods return the same error types, spelled in different ways.
struct Clerk;

#[zlink::interface("org.example.library")]
impl Clerk {
    async fn sort(&self) -> Result<(), GiveBackError> {
        Err(GiveBackError::Closed)
    }

    async fn stamp(&self) -> Result<(), self::GiveBackError> {
        Err(GiveBackError::Closed)
    }

    async fn file(&self) -> Result<(), varlink_service::Error<'_>> {
        Err(varlink_service::Error::PermissionDenied)
    }

    async fn unfile(&self) -> Result<(), zlink::varlink_service::Error<'_>> {
        Err(varlink_service::Error::PermissionDenied)
    }

    #[zlink(more)]
    async fn call_in(
        &self,
        _more: bool,
    ) -> impl Stream<Item = Result<Reply<Book>, GiveBackError>> + Unpin {
        stream::iter([Err(GiveBackError::Closed)])
    }

    #[zlink(more)]
    async fn call_out(
        &self,
        _more: bool,
    ) -> impl Stream<Item = Result<Reply<Book>, self::GiveBackError>> + Unpin {
        stream::iter([Err(GiveBackError::Closed)])
    }
}

struct Library;

#[zlink::interface(interface = "org.example.library")]
impl Library {
    async fn audit(&self) -> Result<(), AuditError> {
        Err(varlink_service::Error::PermissionDenied.into())
    }

    async fn lend(&self, title: String) -> Result<(), LendError> {
        if title.is_empty() {
            return Err(LendError::NotFound { title });
        }

        let borrower = "Ada".to_string();
        Err(LendError::AlreadyLent {
            loan: Loan { borrower },
        })
    }

    async fn renew(&self, title: String) -> Result<(), LendError> {
        if title.is_empty() {
            return Err(LendError::NotFound { title });
        }

        let borrower = "Ada".to_string();
        Err(LendError::Overdue {
            reminder: Reminder {
                loan: Loan { borrower },
                days: 3,
            },
        })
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
        stream::iter([Err(ListError::Interrupted { cause: Cause::Fire })])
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
    Outdated { edition: Edition },
}

#[derive(Debug, Serialize, Deserialize, introspect::CustomType)]
struct Edition {
    year: u32,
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
    AlreadyLent { loan: Loan },
    Overdue { reminder: Reminder },
}

/// An inline object of the description, with a custom type in it.
#[derive(Debug, Serialize, Deserialize, introspect::Type)]
struct Reminder {
    loan: Loan,
    days: u32,
}

/// A custom type that only errors use.
#[derive(Debug, Serialize, Deserialize, introspect::CustomType)]
struct Loan {
    borrower: String,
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
    Interrupted { cause: Cause },
}

#[derive(Debug, Serialize, Deserialize, introspect::CustomType)]
enum Cause {
    Fire,
    Flood,
}
