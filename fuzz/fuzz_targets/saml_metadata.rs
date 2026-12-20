#![no_main]
use libfuzzer_sys::fuzz_target;
use saml_rs::{EntityId, IdpDescriptor, MetadataTrustPolicy};

fuzz_target!(|data: &[u8]| {
    let Ok(xml) = std::str::from_utf8(data) else { return };
    let entity = EntityId::try_new("https://idp.example.test/metadata".to_string()).unwrap();
    // The operator-provided metadata parser must reject malformed XML without panicking.
    let _ = IdpDescriptor::from_metadata_xml(entity, xml, MetadataTrustPolicy::Unverified);
});
