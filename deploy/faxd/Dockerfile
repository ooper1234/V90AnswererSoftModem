# The fax answerer (faxd): BinModem 5.10.0's fax engine (V.34 half-duplex
# Super G3, V.17, V.29, V.27 ter; error correction, and greyscale and colour
# pages as JPEG, T.30 Annex E) on an AudioSocket. BinModem is fetched at its
# v5.10.0 tag and checked against the commit, faxd/ is added as a crate of
# its workspace, and faxd/binmodem-5.10.0.patch applied (station names with
# letters; V.34 page dropouts ridden through).
FROM rust:1-trixie AS build
# BinModem's line crate builds its sound-card support (ALSA, PulseAudio,
# PipeWire through bindgen) whatever is used; faxd itself links none of it.
RUN apt-get update && apt-get install -y --no-install-recommends \
        pkg-config libasound2-dev libpulse-dev libpipewire-0.3-dev libclang-dev \
 && rm -rf /var/lib/apt/lists/*
ARG BINMODEM_URL=https://github.com/CasualArclamp/BinModem.git
ARG BINMODEM_TAG=v5.10.0
ARG BINMODEM_COMMIT=8343be82c2bced5f9422d9b269de74d28c4ca1f5
RUN git clone --depth 1 --branch "$BINMODEM_TAG" "$BINMODEM_URL" /src \
 && test "$(git -C /src rev-parse HEAD)" = "$BINMODEM_COMMIT"
WORKDIR /src
COPY faxd/ crates/faxd/
RUN git apply crates/faxd/binmodem-5.10.0.patch \
 && cargo build --release -p faxd \
 && cargo test --release -p faxd

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends libtiff-tools && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/faxd /opt/faxd/faxd
COPY --from=build /src/LICENSE /opt/faxd/BinModem-LICENSE
COPY deploy/faxd/run.sh /opt/faxd/run.sh
ENTRYPOINT ["sh", "/opt/faxd/run.sh"]
