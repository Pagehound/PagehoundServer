FROM rust:1.100-trixie AS browser
WORKDIR /src
ADD --checksum=sha256:98086fb6ceb07d67906c476c7d1ea86fa1a0c6b8ccf5d1023acdaf7088fec862 https://github.com/wasm-bindgen/wasm-bindgen/releases/download/0.2.131/wasm-bindgen-0.2.131-x86_64-unknown-linux-musl.tar.gz /tmp/wasm.tar.gz
RUN rustup target add wasm32-unknown-unknown && \
    tar -xzf /tmp/wasm.tar.gz --strip-components=1 -C /usr/local/bin wasm-bindgen-0.2.131-x86_64-unknown-linux-musl/wasm-bindgen
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
RUN sh crates/browser/build.sh

FROM rust:1.100-trixie AS native
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends clang libclang-dev cmake bzip2 && rm -rf /var/lib/apt/lists/*
ADD --checksum=sha256:aa6c181dc00285bb56ad0c9d7dcce77e536d44e265f96cb87da29cc8761ab242 https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/sherpa-onnx-v2.0.4-linux-x64-shared-lib.tar.bz2 /tmp/sherpa.tar.bz2
RUN tar -xjf /tmp/sherpa.tar.bz2 -C /opt
# Never specialize a distributed binary for the build runner's CPU.
ENV SHERPA_ONNX_LIB_DIR=/opt/sherpa-onnx-v2.0.4-linux-x64-shared-lib/lib GGML_NATIVE=OFF

COPY PRIVACY.md ./

FROM native AS checks
RUN rustup component add rustfmt clippy && rustup target add wasm32-unknown-unknown
COPY --from=browser /src/Cargo.toml /src/Cargo.lock ./
COPY --from=browser /src/crates/ crates/
COPY crates/analysis/fixtures/ crates/analysis/fixtures/
COPY crates/analysis/examples/ crates/analysis/examples/
ENV LD_LIBRARY_PATH=$SHERPA_ONNX_LIB_DIR CARGO_BUILD_JOBS=4 CARGO_PROFILE_TEST_DEBUG=0
RUN cargo fmt --all --check && \
    cargo clippy --locked --workspace --all-targets --features web-ui,speech -- -D warnings && \
    cargo clippy --locked -p pagehound-browser --target wasm32-unknown-unknown -- -D warnings && \
    cargo test --locked --workspace --all-targets && \
    cargo test --locked --workspace --all-targets --features web-ui,speech

FROM native AS cuda-builder
ADD --checksum=sha256:d0d4ef986a44400f9db33c600ef33a985175e7cc63d805a10e1839c7a1e78f5f https://developer.download.nvidia.com/compute/cuda/repos/debian13/x86_64/cuda-keyring_1.1-1_all.deb /tmp/cuda-keyring.deb
RUN dpkg -i /tmp/cuda-keyring.deb && apt-get update && \
    apt-get install -y --no-install-recommends cuda-nvcc-13-1 libcublas-dev-13-1 && \
    rm -rf /var/lib/apt/lists/* && mkdir /opt/runtime && \
    cp -L /usr/local/cuda/lib64/libcudart.so.13 /usr/local/cuda/lib64/libcublas.so.13 \
      /usr/local/cuda/lib64/libcublasLt.so.13 /opt/runtime/
COPY --from=browser /src/Cargo.toml /src/Cargo.lock ./
COPY --from=browser /src/crates/ crates/
# Include portable PTX for Turing and newer, and native code for the RTX 30 series.
ARG CUDAARCHS="75-virtual;80-virtual;86"
ENV PATH="/usr/local/cuda/bin:$PATH" CMAKE_CUDA_ARCHITECTURES=$CUDAARCHS
RUN CMAKE_BUILD_PARALLEL_LEVEL=2 cargo build --release --locked -p pagehound-server --features web-ui,cuda -j 3

FROM native AS cpu-builder
COPY --from=browser /src/Cargo.toml /src/Cargo.lock ./
COPY --from=browser /src/crates/ crates/
RUN cargo build --release --locked -p pagehound-server --features web-ui,speech -j 4

FROM debian:trixie-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg ca-certificates libmobi-tools util-linux coreutils && rm -rf /var/lib/apt/lists/*
RUN install -d -o 10001 -g 10001 -m 0700 /state
ENV LD_LIBRARY_PATH=/opt/pagehound/lib:/usr/local/nvidia/lib:/usr/local/nvidia/lib64
USER 10001:10001
WORKDIR /
ENV SQLITE_TMPDIR=/state
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/pagehound", "--state", "/state"]
CMD ["--help"]

FROM runtime AS shared
COPY LICENSE NOTICE crates/server/src/brand/*OFL.txt /usr/share/doc/pagehound/
COPY licenses/ /usr/share/doc/pagehound/licenses/
COPY --from=native /opt/sherpa-onnx-v2.0.4-linux-x64-shared-lib/lib/ /opt/pagehound/lib/

FROM shared AS cuda
ENV NVIDIA_DRIVER_CAPABILITIES=compute,utility
COPY --from=cuda-builder /usr/share/doc/cuda-cudart-13-1/copyright /usr/share/doc/pagehound/licenses/CUDA.txt
COPY --from=cuda-builder /usr/share/doc/libcublas-13-1/copyright /usr/share/doc/pagehound/licenses/cuBLAS.txt
COPY --from=cuda-builder /opt/runtime/ /opt/pagehound/lib/
COPY --from=cuda-builder /src/target/release/pagehound-server /usr/local/bin/pagehound

# The CPU image is the default for docker build.
FROM shared AS cpu
COPY --from=cpu-builder /src/target/release/pagehound-server /usr/local/bin/pagehound
