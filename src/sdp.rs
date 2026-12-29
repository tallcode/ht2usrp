//! Bluetooth Core, Vol 3 Part B §4.7. Only request the service class and
//! protocol descriptor attributes. No discovery subprocess or XML parser.
use crate::bluetooth::Stream;
use anyhow::{bail, ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};

const BASE: u128 = 0x00000000_0000_1000_8000_00805f9b34fb;
const fn short(id: u16) -> u128 {
    BASE | ((id as u128) << 96)
}
const SPP: u128 = short(0x1101);
const GAIA: u128 = 0x00001107_d102_11e1_9b23_00025b00a5a5;
const BROWSE: u128 = short(0x1002);
const AOC: u128 = 0x39144315_32fa_40db_85ed_fbfeba2d86e6;
const GENERIC: u128 = short(0x1203);
const RFCOMM: u128 = short(3);
const MAX_PART: usize = 512;
type Services = BTreeMap<u128, BTreeSet<u8>>;

fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (bytes, rest) = input
        .split_at_checked(n)
        .context("truncated SDP response")?;
    *input = rest;
    Ok(bytes)
}

fn number(bytes: &[u8]) -> u128 {
    bytes.iter().fold(0, |n, b| (n << 8) | u128::from(*b))
}

fn element<'a>(input: &mut &'a [u8]) -> Result<(u8, &'a [u8])> {
    let header = take(input, 1)?[0];
    let len = match header & 7 {
        n @ 0..=4 => {
            if header == 0 {
                0
            } else {
                1 << n
            }
        }
        n => number(take(input, 1 << (n - 5))?) as usize,
    };
    Ok((header >> 3, take(input, len)?))
}
fn sequence<'a>(input: &mut &'a [u8]) -> Result<&'a [u8]> {
    let (kind, bytes) = element(input)?;
    ensure!(kind == 6, "expected SDP sequence");
    Ok(bytes)
}
fn uuid(input: &mut &[u8]) -> Result<u128> {
    let (kind, bytes) = element(input)?;
    ensure!(kind == 3, "expected SDP UUID");
    match bytes.len() {
        2 | 4 => Ok(BASE | number(bytes) << 96),
        16 => Ok(number(bytes)),
        n => bail!("invalid SDP UUID length {n}"),
    }
}

fn parse_stack(mut protocols: &[u8], channels: &mut BTreeSet<u8>) -> Result<()> {
    while !protocols.is_empty() {
        let mut descriptor = sequence(&mut protocols)?;
        if uuid(&mut descriptor)? == RFCOMM && !descriptor.is_empty() {
            let (kind, channel) = element(&mut descriptor)?;
            if kind == 1 && channel.len() == 1 && (1..=30).contains(&channel[0]) {
                channels.insert(channel[0]);
            }
        }
    }
    Ok(())
}

fn parse(mut data: &[u8], found: &mut Services) -> Result<()> {
    let mut records = sequence(&mut data)?;
    ensure!(data.is_empty(), "trailing SDP data");
    while !records.is_empty() {
        let mut record = sequence(&mut records)?;
        let mut classes = BTreeSet::new();
        let mut protocols = None;
        while !record.is_empty() {
            let (kind, id) = element(&mut record)?;
            ensure!(kind == 1 && id.len() == 2, "invalid SDP attribute ID");
            match number(id) {
                1 => {
                    let mut values = sequence(&mut record)?;
                    while !values.is_empty() {
                        classes.insert(uuid(&mut values)?);
                    }
                }
                4 => {
                    ensure!(protocols.is_none(), "duplicate SDP protocol list");
                    protocols = Some(element(&mut record)?);
                }
                _ => {
                    element(&mut record)?;
                }
            }
        }
        // Never mistake the AT port of a headset/hands-free service for AOC.
        if classes.len() > 1 {
            classes.remove(&GENERIC);
        }
        classes.retain(|id| matches!(*id, SPP | GAIA | AOC | GENERIC));
        if classes.is_empty() {
            continue;
        }
        // Core Vol 3 Part B §5.1.5 permits a single protocol stack or
        // alternatives. Collect all candidates before testing uniqueness.
        let mut channels = BTreeSet::new();
        match protocols {
            Some((6, stack)) => parse_stack(stack, &mut channels)?,
            Some((7, mut alternatives)) => {
                while !alternatives.is_empty() {
                    parse_stack(sequence(&mut alternatives)?, &mut channels)?;
                }
            }
            Some(_) => bail!("invalid SDP protocol descriptor list"),
            None => continue,
        }
        if !channels.is_empty() {
            for id in classes {
                found.entry(id).or_default().extend(&channels);
            }
        }
    }
    Ok(())
}

fn request(service: u128, id: u16, continuation: &[u8]) -> Vec<u8> {
    let mut out = vec![6, 0, 0, 0, 0];
    out[1..3].copy_from_slice(&id.to_be_bytes());
    if matches!(service, AOC | GAIA) {
        out.extend([0x35, 17, 0x1c]);
        out.extend(service.to_be_bytes());
    } else {
        out.extend([0x35, 3, 0x19]);
        out.extend(((service >> 96) as u16).to_be_bytes());
    }
    out.extend((MAX_PART as u16).to_be_bytes());
    out.extend([0x35, 6, 9, 0, 1, 9, 0, 4]);
    out.push(continuation.len() as u8);
    out.extend(continuation);
    let size = (out.len() - 5) as u16;
    out[3..5].copy_from_slice(&size.to_be_bytes());
    out
}

fn response(mut pdu: &[u8], id: u16, assembled: &mut Vec<u8>) -> Result<Option<Vec<u8>>> {
    let header = take(&mut pdu, 5)?;
    ensure!(
        header[1..3] == id.to_be_bytes() && number(&header[3..]) == pdu.len() as u128,
        "SDP transaction/length mismatch"
    );
    let count = number(take(&mut pdu, 2)?) as usize;
    if header[0] == 1 {
        // Some radios reject public browsing or a vendor UUID query.
        // Never use incomplete records or retry a broken continuation.
        ensure!(
            assembled.is_empty(),
            "SDP continuation rejected {count:#06x}"
        );
        ensure!((1..=4).contains(&count), "SDP server error {count:#06x}");
        tracing::warn!("SDP query {id} rejected, error {count:#06x}");
        return Ok(None);
    }
    ensure!(
        header[0] == 7 && (2..=MAX_PART).contains(&count),
        "invalid SDP response"
    );
    let body = take(&mut pdu, count)?;
    let len = take(&mut pdu, 1)?[0] as usize;
    ensure!(len <= 16 && pdu.len() == len, "bad SDP continuation");
    assembled.extend(body);
    Ok(Some(pdu.to_vec()))
}

async fn search(socket: &Stream, service: u128, id: &mut u16, found: &mut Services) -> Result<()> {
    let mut assembled = Vec::new();
    let mut continuation = Vec::new();
    let mut buf = [0; 1024];
    for _ in 0..64 {
        *id += 1;
        socket.write(&request(service, *id, &continuation)).await?;
        let n = socket.read(&mut buf).await?;
        let Some(next) = response(&buf[..n], *id, &mut assembled)? else {
            return Ok(());
        };
        continuation = next;
        if continuation.is_empty() {
            return parse(&assembled, found);
        }
    }
    bail!("too many SDP fragments")
}

fn select(found: &Services, service: u128, role: &str) -> Result<u8> {
    let channels = found.get(&service).cloned().unwrap_or_default();
    match channels.len() {
        1 => channels.first().copied().context("missing RFCOMM channel"),
        _ => bail!("expected one {role} channel for {service:032x}, got {channels:?}. Check pairing or set {role}_channel"),
    }
}

pub async fn discover(socket: &Stream, mut control: u8, mut audio: u8) -> Result<(u8, u8)> {
    let mut found = Services::new();
    let mut id = 0;
    // Some firmware omits the public browse group. Query missing UUIDs directly.
    search(socket, BROWSE, &mut id, &mut found).await?;
    for (channel, role, preferred, fallback, name) in [
        (&mut control, "control", SPP, GAIA, "GAIA"),
        (
            &mut audio,
            "audio",
            AOC,
            GENERIC,
            "standalone Generic Audio",
        ),
    ] {
        if *channel != 0 {
            continue;
        }
        if !found.contains_key(&preferred) {
            search(socket, preferred, &mut id, &mut found).await?;
        }
        if found.contains_key(&preferred) {
            *channel = select(&found, preferred, role)?;
            continue;
        }
        if !found.contains_key(&fallback) {
            search(socket, fallback, &mut id, &mut found).await?;
        }
        *channel = select(&found, fallback, role)?;
        tracing::warn!("SDP {role} fallback to {name} channel {channel}");
    }
    ensure!(
        control != audio,
        "control and audio RFCOMM channels must differ"
    );
    Ok((control, audio))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn seq(data: Vec<u8>) -> Vec<u8> {
        let mut out = vec![0x35, data.len() as u8];
        out.extend(data);
        out
    }
    fn record(ids: &[u128], ch: u8) -> Vec<u8> {
        let stack = seq(seq(vec![0x19, 0, 3, 8, ch]));
        record_with_protocols(ids, stack)
    }
    fn record_with_protocols(ids: &[u128], protocols: Vec<u8>) -> Vec<u8> {
        let mut classes = Vec::new();
        for id in ids {
            classes.push(0x1c);
            classes.extend(id.to_be_bytes());
        }
        let mut record = vec![9, 0, 1];
        record.extend(seq(classes));
        record.extend([9, 0, 4]);
        record.extend(protocols);
        seq(record)
    }
    async fn simulate(queries: Vec<(u128, Option<Vec<u8>>)>) -> Result<(u8, u8)> {
        let (client, server) = Stream::pair();
        let respond = async {
            for (i, (service, records)) in queries.into_iter().enumerate() {
                let id = (i + 1) as u16;
                let expected = request(service, id, &[]);
                let mut packet = vec![0; expected.len()];
                let mut pos = 0;
                while pos < packet.len() {
                    pos += server.read(&mut packet[pos..]).await?;
                }
                assert_eq!(packet, expected);
                if service == GAIA {
                    assert_eq!(
                        &packet[7..24],
                        &[
                            0x1c, 0, 0, 0x11, 7, 0xd1, 2, 0x11, 0xe1, 0x9b, 0x23, 0, 2, 0x5b, 0,
                            0xa5, 0xa5
                        ]
                    );
                }
                let response = if let Some(records) = records {
                    let data = seq(records);
                    let mut reply = vec![
                        7,
                        0,
                        id as u8,
                        0,
                        (data.len() + 3) as u8,
                        0,
                        data.len() as u8,
                    ];
                    reply.extend(data);
                    reply.push(0);
                    reply
                } else {
                    vec![1, 0, id as u8, 0, 2, 0, 3]
                };
                server.write(&response).await?;
            }
            Ok(())
        };
        let (channels, ()) = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            tokio::try_join!(discover(&client, 0, 0), respond)
        })
        .await??;
        Ok(channels)
    }
    #[tokio::test]
    async fn browse_prefers_spp_and_aoc_with_alternative_stacks() -> Result<()> {
        let mut alternatives = seq([
            seq(seq(vec![0x19, 1, 0])),
            seq(seq(vec![0x19, 0, 3, 8, 11])),
        ]
        .concat());
        alternatives[0] = 0x3d;
        let records = [
            record(&[GAIA], 9),
            record(&[SPP], 7),
            record(&[GENERIC], 10),
            record_with_protocols(&[AOC], alternatives),
        ]
        .concat();
        assert_eq!(simulate(vec![(BROWSE, Some(records))]).await?, (7, 11));
        Ok(())
    }
    #[tokio::test]
    async fn rejected_browse_uses_direct_queries_and_unambiguous_fallbacks() -> Result<()> {
        let channels = simulate(vec![
            (BROWSE, None),
            (SPP, Some(vec![])),
            (GAIA, Some(record(&[GAIA], 9))),
            (AOC, None),
            (
                GENERIC,
                Some(
                    [
                        record(&[short(0x111e), GENERIC], 10),
                        record(&[GENERIC], 12),
                    ]
                    .concat(),
                ),
            ),
        ])
        .await?;
        assert_eq!(channels, (9, 12));
        let records = [record(&[GAIA], 9), record(&[GAIA], 8)].concat();
        let error = simulate(vec![(BROWSE, Some(records)), (SPP, Some(vec![]))])
            .await
            .unwrap_err();
        assert!(error.to_string().contains("expected one control channel"));
        Ok(())
    }
    #[test]
    fn selection_rejects_headsets_and_ambiguity() -> Result<()> {
        let mut found = Services::new();
        parse(
            &seq([
                record(&[SPP], 7),
                record(&[short(0x111e), GENERIC], 10),
                record(&[AOC], 11),
            ]
            .concat()),
            &mut found,
        )?;
        assert_eq!(select(&found, SPP, "control")?, 7);
        assert_eq!(select(&found, AOC, "audio")?, 11);
        assert!(!found.contains_key(&GENERIC));
        parse(&seq(record(&[AOC], 8)), &mut found)?;
        assert!(select(&found, AOC, "audio").is_err());
        Ok(())
    }
    #[test]
    fn continuation_and_truncation() -> Result<()> {
        let query = request(short(0x1002), 1, &[]);
        assert_eq!(
            query,
            [6, 0, 1, 0, 16, 0x35, 3, 0x19, 0x10, 2, 2, 0, 0x35, 6, 9, 0, 1, 9, 0, 4, 0]
        );
        let mut body = vec![];
        assert_eq!(
            response(&[7, 0, 1, 0, 6, 0, 2, 0x35, 2, 1, 8], 1, &mut body)?,
            Some(vec![8])
        );
        assert!(response(&[1, 0, 2, 0, 2, 0, 5], 2, &mut body).is_err());
        assert_eq!(
            response(&[7, 0, 2, 0, 5, 0, 2, 0x35, 0, 0], 2, &mut body)?,
            Some(vec![])
        );
        parse(&body, &mut Services::new())?;
        let valid = seq(record(&[SPP], 1));
        for n in 0..valid.len() {
            assert!(parse(&valid[..n], &mut Services::new()).is_err());
        }
        assert!(response(&[7, 0, 1, 0, 5, 0, 2, 0x35, 0, 0], 2, &mut body).is_err());
        Ok(())
    }
}
