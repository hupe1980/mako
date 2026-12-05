# mako-messkonzept

Determine which Lokationen a grid connection requires and which Messkonzepte in the Netzbetreiber’s catalogue fit its devices.

Use `Netzanschluss::lokationsbuendel()` to list the required Lokationen and their sources. Pass those bundles to `Catalogue::matching` to find the operator’s matching Messkonzepte. For a planned installation, `Change::between` identifies the Lokationen it adds or removes.

[API reference](https://docs.rs/mako-messkonzept)
