//! Optional supplied-data consistency checks. No external lookup, time or origin proof.
use super::{
    codec::*,
    schema::{binding, typed_ref},
    wire::*,
};
use crate::Result;

fn valid<T: WireData>(v: &T) -> Result<()> {
    encode(v).map(|_| ())
}

pub fn check_report_inputs(
    report: &Report,
    batch: &Batch,
    vector: &AuthorizedVector,
) -> Result<()> {
    valid(report)?;
    valid(batch)?;
    valid(vector)?;
    let vector_ref = typed_ref(
        Domain::Reporting(ReportingDomain::AuthorizedVector),
        vector,
        &batch.authorized_batch_vector_ref.id,
    )?;
    binding(
        vector_ref == batch.authorized_batch_vector_ref
            && vector_ref == report.basis.authorized_batch_vector_ref,
    )?;
    binding(
        report.batch_ref
            == typed_ref(
                Domain::Reporting(ReportingDomain::Batch),
                batch,
                &report.batch_ref.id,
            )?,
    )?;
    binding(batch.sender == vector.sender)?;
    binding(
        report
            .basis
            .rows
            .iter()
            .zip(&vector.roles)
            .all(|(r, a)| r.caller == a.caller && r.purpose == a.purpose),
    )
}

pub fn check_receive_inputs(
    receive: &Receive,
    report: &Report,
    consent: &ConsentRecord,
    configuration: &Configuration,
    connection: &ConnectionDescriptor,
    request_message: &NativeRequestMessage,
) -> Result<()> {
    valid(receive)?;
    valid(report)?;
    valid(consent)?;
    valid(configuration)?;
    valid(connection)?;
    valid(request_message)?;
    binding(
        receive.report_ref
            == typed_ref(
                Domain::Reporting(ReportingDomain::Report),
                report,
                &report.logical_summary_key,
            )?,
    )?;
    binding(
        receive.report_utf8 == report.summary_utf8
            && receive.basis_sha256 == report.basis_sha256
            && receive.logical_summary_key == report.logical_summary_key
            && receive.batch_ref == report.batch_ref
            && receive.authorized_batch_vector_ref == report.basis.authorized_batch_vector_ref
            && receive.summary_policy == report.summary_policy,
    )?;
    binding(report.basis.rows.iter().all(|row| {
        row.caller.authority_id == receive.sender.controller_authority_id
            && row.caller.run_id == receive.sender.run_id
    }))?;
    let grant = &consent.grant;
    binding(
        receive.consent_ref
            == typed_ref(
                Domain::Delivery(DeliveryDomain::Consent),
                consent,
                &consent.consent_id,
            )?,
    )?;
    binding(
        grant.receiver_id == receive.destination.receiver_id
            && grant.sender == receive.sender
            && grant.batch_ref == receive.batch_ref
            && grant.authorized_batch_vector_ref == receive.authorized_batch_vector_ref
            && grant.destination_ref == receive.destination_ref
            && grant.summary_policy == receive.summary_policy,
    )?;
    binding(
        grant.policy_sha256 == hash(Domain::Delivery(DeliveryDomain::Policy), &receive.policy)?,
    )?;
    let configuration_sha = hash(
        Domain::Delivery(DeliveryDomain::Configuration),
        configuration,
    )?;
    let connection_sha = hash(Domain::Delivery(DeliveryDomain::Connection), connection)?;
    binding(
        configuration_sha == grant.configuration_sha256
            && configuration_sha == receive.destination.configuration_sha256
            && connection_sha == grant.connection_sha256
            && connection_sha == receive.destination.connection_sha256
            && connection.model_id == configuration.model_id,
    )?;
    let info = &request_message.info;
    binding(
        info.session_id == receive.destination.session_id
            && info.agent == configuration.agent
            && info.model.model_id == configuration.model_id
            && info.model.provider_id == configuration.provider_id
            && request_message.parts[0].text == receive.report_utf8,
    )
}

pub fn check_receipt_inputs(
    receive: &Receive,
    receipt: &Receipt,
    message: &NativeRequestMessage,
) -> Result<()> {
    valid(receive)?;
    valid(receipt)?;
    valid(message)?;
    binding(receipt.binding_sha256 == hash(Domain::Delivery(DeliveryDomain::Binding), receive)?)?;
    binding(
        receipt.receiver_id == receive.destination.receiver_id
            && receipt.delivery_key == receive.delivery_key
            && receipt.report_ref == receive.report_ref
            && receipt.report_sha256 == receive.report_sha256
            && receipt.report_bytes == receive.report_bytes
            && receipt.batch_ref == receive.batch_ref
            && receipt.authorized_batch_vector_ref == receive.authorized_batch_vector_ref
            && receipt.destination_ref == receive.destination_ref
            && receipt.consent_ref == receive.consent_ref,
    )?;
    binding(
        receipt.policy_sha256 == hash(Domain::Delivery(DeliveryDomain::Policy), &receive.policy)?,
    )?;
    binding(
        receipt.message.message_sha256 == hash(Domain::Delivery(DeliveryDomain::Message), message)?
            && receipt.message.session_id == message.info.session_id
            && receipt.message.message_id == message.info.id
            && receipt.message.part_ids == [message.parts[0].id.clone()]
            && message.info.session_id == receive.destination.session_id
            && message.parts[0].text == receive.report_utf8,
    )
}

pub fn check_publication_inputs(
    publication: &Publication,
    message: &NativeSummaryMessage,
    destination: &Destination,
    configuration: &Configuration,
    receipt: &Receipt,
) -> Result<()> {
    valid(publication)?;
    valid(message)?;
    valid(destination)?;
    valid(configuration)?;
    valid(receipt)?;
    binding(
        publication.message_sha256 == hash(Domain::Delivery(DeliveryDomain::Message), message)?,
    )?;
    binding(
        publication.delivery_key == receipt.delivery_key
            && receipt.receiver_id == destination.receiver_id
            && publication.parent_message_id == receipt.message.message_id
            && publication.parent_message_id == message.info.parent_id
            && publication.assistant_message_id == message.info.id
            && publication.session_id == message.info.session_id
            && publication.session_id == receipt.message.session_id
            && publication.session_id == destination.session_id
            && publication.summary_utf8 == message.parts[0].text,
    )?;
    binding(
        message.info.agent == configuration.agent
            && message.info.model_id == configuration.model_id
            && message.info.provider_id == configuration.provider_id
            && message.info.path.cwd == destination.directory
            && message.info.path.root == destination.directory
            && hash(
                Domain::Delivery(DeliveryDomain::Configuration),
                configuration,
            )? == destination.configuration_sha256
            && receipt.destination_ref.sha256
                == hash(Domain::Delivery(DeliveryDomain::Destination), destination)?,
    )
}

pub fn check_read_binding(
    selector: &Selector,
    authority: &ReadAuthority,
    receipt: &Receipt,
) -> Result<()> {
    valid(selector)?;
    valid(authority)?;
    valid(receipt)?;
    binding(
        selector.receiver_id == authority.receiver_id
            && selector.receiver_id == receipt.receiver_id
            && selector.delivery_key == authority.delivery_key
            && selector.delivery_key == receipt.delivery_key
            && selector.expected_binding_sha256 == authority.binding_sha256
            && selector.expected_binding_sha256 == receipt.binding_sha256
            && selector.read_authorization_ref
                == typed_ref(
                    Domain::Delivery(DeliveryDomain::ReadAuthority),
                    authority,
                    &authority.read_id,
                )?,
    )
}

pub fn check_exchange(request: &Request, reply: &Reply) -> Result<()> {
    valid(request)?;
    valid(reply)?;
    binding(reply.id.as_ref() == Some(&request.id))?;
    if let Parameters::Receive(receive) = &request.params {
        binding(reply.runtime_id == receive.destination.runtime_id)?;
    }
    if let Some(result) = reply.result.as_deref() {
        match (&request.params, request.method.as_str(), result) {
            (
                Parameters::Receive(r),
                "handoff_receive",
                Success::Received {
                    receipt, status, ..
                },
            ) => {
                binding(
                    status
                        .scheduling
                        .runtime_id
                        .as_ref()
                        .is_none_or(|runtime| runtime == &r.destination.runtime_id),
                )?;
                binding(
                    receipt.delivery_key == r.delivery_key
                        && receipt.binding_sha256
                            == hash(Domain::Delivery(DeliveryDomain::Binding), r)?,
                )?;
                binding(
                    receipt.receiver_id == r.destination.receiver_id
                        && receipt.report_ref == r.report_ref
                        && receipt.report_sha256 == r.report_sha256
                        && receipt.report_bytes == r.report_bytes
                        && receipt.batch_ref == r.batch_ref
                        && receipt.authorized_batch_vector_ref == r.authorized_batch_vector_ref
                        && receipt.destination_ref == r.destination_ref
                        && receipt.consent_ref == r.consent_ref
                        && receipt.message.session_id == r.destination.session_id
                        && receipt.policy_sha256
                            == hash(Domain::Delivery(DeliveryDomain::Policy), &r.policy)?,
                )?;
            }
            (Parameters::Selector(s), "handoff_lookup", Success::Lookup { receipt, .. }) => {
                if let Some(r) = receipt {
                    binding(
                        r.receiver_id == s.receiver_id
                            && r.delivery_key == s.delivery_key
                            && r.binding_sha256 == s.expected_binding_sha256,
                    )?;
                }
            }
            (Parameters::Selector(s), "handoff_status", Success::Status { status, .. }) => {
                if let Some(r) = status {
                    binding(
                        r.receiver_id == s.receiver_id
                            && r.delivery_key == s.delivery_key
                            && r.binding_sha256 == s.expected_binding_sha256,
                    )?;
                }
            }
            _ => return Err(crate::Error("native_delivery_binding")),
        }
    }
    Ok(())
}
