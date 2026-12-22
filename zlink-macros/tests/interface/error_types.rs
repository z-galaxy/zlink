//! Tests for the error types of methods, and the errors in the descriptions of interfaces.

use futures_util::{Stream, stream};
use serde::Serialize;
use zlink::{
    Reply, introspect,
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
}

#[derive(Debug, Serialize, introspect::Type)]
struct Book {
    title: String,
}
