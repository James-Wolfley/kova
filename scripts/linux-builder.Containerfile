FROM docker.io/library/ubuntu@sha256:9040fa528ca1bf83869d9572c53fa2047335e980ac5606774b369d3363d97591
RUN test "$(getconf GNU_LIBC_VERSION)" = "glibc 2.35" && \
    apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    ca-certificates curl git build-essential clang libclang-dev cmake ninja-build pkg-config \
    libpipewire-0.3-dev libspa-0.2-dev libwayland-dev libxkbcommon-dev \
    libx11-dev libxcb1-dev libxkbcommon-x11-dev libfontconfig1-dev libdbus-1-dev \
    libbz2-dev python3 perl
# Jammy itself lacks glslc. Scope LunarG's key to the Vulkan repository.
RUN curl -fsSL https://packages.lunarg.com/lunarg-signing-key-pub.asc -o /usr/share/keyrings/lunarg.asc && \
    echo 'aa1c3c29673140e77f0d6a9aaeed5d9b5621e305ead51c59fae4458bbb4df92b  /usr/share/keyrings/lunarg.asc' | sha256sum -c - && \
    echo 'deb [signed-by=/usr/share/keyrings/lunarg.asc] https://packages.lunarg.com/vulkan jammy main' >/etc/apt/sources.list.d/vulkan.list && \
    apt-get update && apt-get install -y --no-install-recommends libvulkan-dev vulkan-headers spirv-headers shaderc && \
    test -f /usr/include/vulkan/vulkan.h && \
    glslc --version && rm -rf /var/lib/apt/lists/*
COPY --from=ghcr.io/astral-sh/uv@sha256:1f2af0857cdeac11a70fd1cea66c5b06bcdac804ea4147690816468f5bf9cea2 /uv /usr/local/bin/uv
ENV UV_PYTHON_INSTALL_DIR=/opt/python
RUN apt-get update && apt-get install -y --no-install-recommends libasound2-dev patch && \
    rm -rf /var/lib/apt/lists/* && \
    uv venv --python 3.12.12 /opt/build-tools && \
    uv pip install --python /opt/build-tools/bin/python cmake==4.2.3 && uv cache clean
ENV PATH=/opt/build-tools/bin:$PATH
# libspa-rs builds video bindings even for audio-only clients. The Jammy
# video header predates spa_video_info_raw.flags. Extract headers only,
# retaining Jammy's actual PipeWire runtime, linker and libc.
RUN echo 'deb https://archive.ubuntu.com/ubuntu noble main universe' >/tmp/noble.list && \
    cd /tmp && apt-get -o Dir::Etc::sourcelist=/tmp/noble.list -o Dir::Etc::sourceparts=- update && \
    apt-get -o Dir::Etc::sourcelist=/tmp/noble.list -o Dir::Etc::sourceparts=- download libspa-0.2-dev && \
    dpkg-deb -x libspa-0.2-dev_*.deb /tmp/spa && \
    cp -a /tmp/spa/usr/include/spa-0.2/. /usr/include/spa-0.2/ && \
    rm -rf /tmp/spa /tmp/noble.list /tmp/libspa-0.2-dev_*.deb /var/lib/apt/lists/*
