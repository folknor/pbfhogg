---
layout: home

hero:
  name: "pbfhogg"
  text: "Fast OpenStreetMap PBF toolkit for Rust"
  tagline: "Read, write, and transform .osm.pbf files at planet scale. Pipelined parallel decoding, blob passthrough, and command-line tools."
  image:
    src: /pbfhogg-logo.svg
    alt: Pbfhogg logo
  actions:
    - theme: brand
      text: Get Started
      link: /guide/
    - theme: alt
      text: CLI Reference
      link: /cli/
    - theme: alt
      text: GitHub
      link: https://github.com/folknor/pbfhogg

features:
  - icon:
      src: /icons/gauge.svg
    title: Planet-Scale Performance
    details: "Blobs are decoded in parallel, and where the input's order and indexes allow it, blobs that a command need not change can be copied without decoding them. The measurements name their commit and host."
    link: /guide/performance
    linkText: Measurements
  - icon:
      src: /icons/wrench.svg
    title: Command-line tools
    details: "inspect, sort, extract, apply-changes, add-locations-to-ways, tags-filter, diff, getid, and more."
  - icon:
      src: /icons/globe.svg
    title: No Protobuf Toolchain
    details: "All protobuf encoding and decoding is hand-rolled wire format. No protoc to install. Pure Rust zlib via zlib-rs."
---
