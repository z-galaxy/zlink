//! Tests for the error types of methods, and the errors in the descriptions of interfaces.

use zlink::{
    service::{Infallible, Interface},
    test_utils::mock_socket::MockSocket,
};

#[test]
fn infallible_has_no_errors_to_list() {
    let description = <Pinger as Interface<MockSocket>>::DESCRIPTION;

    assert_eq!(description.errors().count(), 0);
}

struct Pinger;

#[zlink::interface("org.example.pinger")]
impl Pinger {
    async fn ping(&self) -> Result<(), Infallible> {
        Ok(())
    }
}
