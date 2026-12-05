use super::*;

#[test]
fn opaque_controller_port_is_not_wire_authority() {
    trait NotData<A> {
        fn prove() {}
    }
    struct IfClone;
    struct IfSerialize;
    struct IfDeserialize;
    impl<T: ?Sized> NotData<()> for T {}
    impl<T: ?Sized + Clone> NotData<IfClone> for T {}
    impl<T: ?Sized + serde::Serialize> NotData<IfSerialize> for T {}
    impl<T: serde::de::DeserializeOwned> NotData<IfDeserialize> for T {}
    let _ = <ControllerReporting<'_> as NotData<_>>::prove;
}
