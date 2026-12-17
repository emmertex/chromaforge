## Library

- **Sync across networks:** a paired device can be given an address (`host:port`) in Settings ▸ Sync, tried once a minute when the device isn't found on the network, so devices on different networks (a VPN such as Tailscale) sync. This device keeps the port it listens on from one start to the next (a free one is picked the first time, and again only if it is taken) and lists its own addresses under This Device, each with a Copy button. The address is saved in `peers.json`.
