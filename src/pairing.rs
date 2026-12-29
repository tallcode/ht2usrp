//! A short-lived, application-specific BlueZ agent for one selected device.
use crate::{
    bluez::{self, proxy, Adapter, BluezDeviceInfo, BLUEZ},
    cli::Input,
};
use anyhow::{ensure, Context, Result};
use std::time::Duration;
use tokio::{sync::watch, time::timeout};
use zbus::{fdo::DBusProxy, message::Header, zvariant::ObjectPath, Connection, DBusError};

const PATH: &str = "/org/ht2usrp/agent";
const MANAGER: &str = "org.bluez.AgentManager1";

pub async fn pair(
    bus: &Connection,
    adapter: &Adapter,
    dev: &BluezDeviceInfo,
    input: &Input,
) -> Result<()> {
    let p = bluez::device_proxy(bus, adapter, dev).await?;
    if p.get_property::<bool>("Paired").await? {
        eprintln!(
            "Reusing the BlueZ pairing. Classic Bluetooth authentication can fail after a radio reset \
             or with a BLE-only pairing. If this persists, stop the service and run\n\
             ht2usrp bluetooth pair {} --adapter {} --repair",
            dev.mac, adapter.mac
        );
    } else {
        eprintln!("Pairing. Verify the passkey or enter the PIN when prompted.");
        let agent = register(bus, &dev.path, input).await?;
        let result = timeout(Duration::from_secs(90), p.call::<_, _, ()>("Pair", &())).await;
        if result.is_err() {
            let _ = timeout(
                Duration::from_secs(3),
                p.call::<_, _, ()>("CancelPairing", &()),
            )
            .await;
        }
        agent.close(bus).await?;
        ensure!(!input.cancelled(), "Operation canceled.");
        result
            .context("Pairing timed out")?
            .context("Pairing failed. Put the radio back into pairing mode and retry.")?;
    }
    ensure!(
        p.get_property::<bool>("Paired").await?,
        "BlueZ did not confirm pairing"
    );
    if !p.get_property::<bool>("Trusted").await? {
        p.set_property("Trusted", true)
            .await
            .context("Cannot mark the device as trusted")?;
    }
    ensure!(
        p.get_property::<bool>("Trusted").await?,
        "BlueZ did not confirm that the device is trusted"
    );
    eprintln!(
        "{}  BlueZ confirmed pairing and trust for {} {:?}. \
         The Classic Bluetooth connection still needs testing.",
        adapter.id(),
        dev.mac,
        dev.name
    );
    Ok(())
}

#[derive(Debug, DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum Error {
    Rejected(String),
    Canceled(String),
}
struct Agent {
    owner: String,
    path: String,
    input: Input,
    stop: watch::Sender<bool>,
}

impl Agent {
    fn sender(&self, header: &Header<'_>) -> std::result::Result<(), Error> {
        if header.sender().is_some_and(|n| n.as_str() == self.owner) {
            Ok(())
        } else {
            Err(Error::Rejected("unexpected D-Bus sender".into()))
        }
    }
    fn check(
        &self,
        header: &Header<'_>,
        device: &ObjectPath<'_>,
    ) -> std::result::Result<(), Error> {
        self.sender(header)?;
        if device.as_str() != self.path || *self.stop.borrow() || self.input.cancelled() {
            return Err(Error::Rejected("not the selected device".into()));
        }
        Ok(())
    }
    async fn prompt<T>(
        &self,
        fut: impl std::future::Future<Output = Result<T>>,
    ) -> std::result::Result<T, Error> {
        let mut stop = self.stop.subscribe();
        tokio::select! {
            biased;
            _ = stop.wait_for(|v| *v) => Err(Error::Canceled("pairing canceled".into())),
            result = fut => result.map_err(|_| Error::Canceled("input canceled".into())),
        }
    }
    async fn confirm(&self, text: &str) -> std::result::Result<(), Error> {
        if self.prompt(self.input.confirm(text)).await? {
            Ok(())
        } else {
            Err(Error::Rejected("declined".into()))
        }
    }
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl Agent {
    fn release(&self, #[zbus(header)] header: Header<'_>) -> std::result::Result<(), Error> {
        self.sender(&header)?;
        self.stop.send_replace(true);
        Ok(())
    }
    fn cancel(&self, #[zbus(header)] header: Header<'_>) -> std::result::Result<(), Error> {
        self.release(header)
    }
    async fn request_confirmation(
        &self,
        device: ObjectPath<'_>,
        passkey: u32,
        #[zbus(header)] header: Header<'_>,
    ) -> std::result::Result<(), Error> {
        self.check(&header, &device)?;
        self.confirm(&format!(
            "Does the radio show passkey {passkey:06}? Confirm pairing?"
        ))
        .await
    }
    async fn request_authorization(
        &self,
        device: ObjectPath<'_>,
        #[zbus(header)] header: Header<'_>,
    ) -> std::result::Result<(), Error> {
        self.check(&header, &device)?;
        self.confirm("Allow the selected device to pair?").await
    }
    async fn authorize_service(
        &self,
        device: ObjectPath<'_>,
        uuid: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> std::result::Result<(), Error> {
        self.check(&header, &device)?;
        self.confirm(&format!(
            "Allow the selected device to use Bluetooth service {uuid:?}?"
        ))
        .await
    }
    async fn request_pin_code(
        &self,
        device: ObjectPath<'_>,
        #[zbus(header)] header: Header<'_>,
    ) -> std::result::Result<String, Error> {
        self.check(&header, &device)?;
        let pin = self
            .prompt(
                self.input
                    .line("Enter the radio PIN (visible in the terminal)"),
            )
            .await?;
        if !(1..=16).contains(&pin.len()) || !pin.is_ascii() {
            return Err(Error::Rejected("invalid PIN".into()));
        }
        Ok(pin)
    }
    async fn request_passkey(
        &self,
        device: ObjectPath<'_>,
        #[zbus(header)] header: Header<'_>,
    ) -> std::result::Result<u32, Error> {
        self.check(&header, &device)?;
        let pin = self
            .prompt(
                self.input
                    .line("Enter a 1- to 6-digit passkey (visible in the terminal)"),
            )
            .await?;
        if pin.len() > 6 || !pin.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::Rejected("invalid passkey".into()));
        }
        pin.parse()
            .map_err(|_| Error::Rejected("invalid passkey".into()))
    }
    fn display_pin_code(
        &self,
        device: ObjectPath<'_>,
        pincode: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> std::result::Result<(), Error> {
        self.check(&header, &device)?;
        eprintln!("Enter PIN {pincode:?} on the device.");
        Ok(())
    }
    fn display_passkey(
        &self,
        device: ObjectPath<'_>,
        passkey: u32,
        entered: u16,
        #[zbus(header)] header: Header<'_>,
    ) -> std::result::Result<(), Error> {
        self.check(&header, &device)?;
        eprintln!("Enter {passkey:06} on the device ({entered} digits entered).");
        Ok(())
    }
}

pub struct Registration(watch::Sender<bool>);
pub async fn register(bus: &Connection, device: &str, input: &Input) -> Result<Registration> {
    let manager = proxy(bus, "/org/bluez", MANAGER).await?;
    let owner = DBusProxy::new(bus)
        .await?
        .get_name_owner(BLUEZ.try_into()?)
        .await?;
    let (stop, _) = watch::channel(false);
    let agent = Agent {
        owner: owner.to_string(),
        path: device.to_owned(),
        input: input.clone(),
        stop: stop.clone(),
    };
    ensure!(
        bus.object_server().at(PATH, agent).await?,
        "Pairing is already in progress"
    );
    let register = manager
        .call::<_, _, ()>(
            "RegisterAgent",
            &(ObjectPath::try_from(PATH)?, "KeyboardDisplay"),
        )
        .await;
    if let Err(e) = register {
        bus.object_server().remove::<Agent, _>(PATH).await?;
        return Err(e).context("Cannot register the BlueZ pairing agent");
    }
    Ok(Registration(stop))
}

impl Registration {
    pub async fn close(self, bus: &Connection) -> Result<()> {
        self.0.send_replace(true);
        let manager = proxy(bus, "/org/bluez", MANAGER).await?;
        let result = manager
            .call::<_, _, ()>("UnregisterAgent", &(ObjectPath::try_from(PATH)?,))
            .await;
        bus.object_server().remove::<Agent, _>(PATH).await?;
        result.context("Cannot unregister the BlueZ pairing agent")
    }
}
