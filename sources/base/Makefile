TARGET ?= x86_64-unknown-redox
LINKER ?= $(shell redoxer env which $(shell redoxer env printenv LD))
STRIP ?= $(patsubst %-ld,%-strip,$(LINKER))
BUILD_TYPE ?= release
BUILD_FLAGS ?= --release
CARGO ?= redoxer
CARGO_HOST ?= env -u CARGO -u RUSTFLAGS cargo
# Setting RUSTFLAGS would override Cargo's per-target flags inside redoxer.
STANDALONE_FLAGS_KEY := $(or $(REDOXER_RUSTFLAGS_KEY),RUSTFLAGS)

SRC_DIR ?= $(CURDIR)
BUILD_DIR ?= $(shell pwd)/target/$(TARGET)/build
DESTDIR ?= ./sysroot
SYSROOT ?= $(shell pwd)/target/$(TARGET)/sysroot
TARGET_DIR = $(BUILD_DIR)/$(TARGET)/$(BUILD_TYPE)
BUILD_FLAGS +=  --target-dir $(BUILD_DIR)

INITFS_BINS = ipcd init logd ramfs randd udsd zerod \
	acpid fbbootlogd hwd inputd lived \
	pcid pcid-spawner rtcd vesad redox-slot
INITFS_DRIVERS_BINS = nvmed virtio-blkd virtio-gpud
BASE_BINS = fbcond getty inputd pcid pcid-spawner redoxerd \
	audiod dhcpd ptyd netstack nbdd usbctl fsd mountd redox-slot
DRIVERS_BINS = e1000d ihdad ihdgd ixgbed rtl8139d rtl8168d \
	usbhidd usbhubd usbnetd usbscsid virtio-netd xhcid
SELFTEST_DIRS := $(patsubst selftests/%/Cargo.toml,%,$(wildcard selftests/*/Cargo.toml))
TEST_BINS := $(addsuffix -selftest,$(SELFTEST_DIRS))

ifneq (,$(filter i586-unknown-redox i686-unknown-redox x86_64-unknown-redox,$(TARGET)))
    INITFS_BINS += ps2d
    INITFS_DRIVERS_BINS += ahcid ided
    DRIVERS_BINS += ac97d sb16d vboxd
endif

# FIXME fuse-abi's layout tests require structs containing a u64 to be 8-byte
# aligned on every target, but on 32-bit x86 they are only 4-byte aligned, so
# the crate fails to compile there. Remove this and add virtio-fsd directly to
# DRIVERS_BINS once fuse-abi is fixed.
ifeq (,$(filter i586-unknown-redox i686-unknown-redox,$(TARGET)))
    DRIVERS_BINS += virtio-fsd
endif

ifeq ($(TARGET),aarch64-unknown-redox)
	INITFS_BINS += bcm2835-sdhcid rk3399-mmcd
	BASE_BINS += devmem
	DRIVERS_BINS += rk3399-mmcd
# OHCI driver for device tree platforms. Installed in the rootfs (not the initfs) because
# it spawns the class drivers (usbhidd etc.) from /usr/lib/drivers; started by
# init.d/10_ohcid.service. DWC3 USB3 controllers are driven by xhcid --dt
# (init.d/10_xhcid-dwc3.service).
	DRIVERS_BINS += ohcid
# USB video class (webcams); needs isochronous transfers, which only ohcid's EHCI backend has.
	DRIVERS_BINS += uvcd
# Pinebook Pro power daemon (RTC, fuel gauge, DC-in); init.d/05_rk3399-powerd.service.
	DRIVERS_BINS += rk3399-powerd
# Pinebook Pro audio (ES8316, I2S1, PL330); init.d/15_rk3399-audiod.service.
	DRIVERS_BINS += rk3399-audiod
# Pinebook Pro Wi-Fi (BCM43456 SDIO); init.d/09_rk3399-wifid.service.
	DRIVERS_BINS += rk3399-wifid
# Pinebook Pro Bluetooth (BCM4345C5 on UART0); init.d/09_rk3399-btd.service.
	DRIVERS_BINS += rk3399-btd
# RK3399 SPI NOR flash; init.d/12_rk3399-spinord.service.
	DRIVERS_BINS += rk3399-spinord
# RK3399 Mali-T860 GPU bring-up; init.d/12_rk3399-gpud.service parks it.
	DRIVERS_BINS += rk3399-gpud
# On-demand USB-C display driver. No automatic PD negotiation at boot.
	DRIVERS_BINS += rk3399-dpd
endif

# For testing/benchmarking only
# BASE_BINS += drawbench

# Crates outside the workspace, each built on its own (but installed like
# the others).
STANDALONE_BINS = redox-slot
INITFS_CARGO_ARGS = $(foreach bin,$(filter-out $(STANDALONE_BINS),$(INITFS_BINS)),-p $(bin))
INITFS_DRIVERS_CARGO_ARGS = $(foreach bin,$(INITFS_DRIVERS_BINS),-p $(bin))
BASE_CARGO_ARGS = $(foreach bin,$(filter-out $(STANDALONE_BINS),$(BASE_BINS)),-p $(bin))
DRIVERS_CARGO_ARGS = $(foreach bin,$(DRIVERS_BINS),-p $(bin))
TEST_CARGO_ARGS = $(foreach bin,$(TEST_BINS),-p $(bin))

.PHONY: all base install install-base test test-gui test-ipcd selftests test-selftests test-virtio-fs

all: base
install: install-base

clean:
	rm -rf $(SRC_DIR)/target $(SRC_DIR)/sysroot $(SYSROOT) $(TARGET_DIR)

# test if booting
test: all
	$(MAKE) install
	REDOXER_SYSROOT=$(DESTDIR) redoxer exec true

test-selftests: all
	$(MAKE) install
	$(MAKE) selftests
	@for bin in $(TEST_BINS); do \
		cp -v "$(TARGET_DIR)/$$bin" "$(DESTDIR)/usr/bin"; \
	done
	@for d in $(SELFTEST_DIRS); do \
		run="$(SRC_DIR)/selftests/$$d/scripts/redoxer-run.sh"; \
		if [ -x "$$run" ]; then \
			REDOXER_SYSROOT=$(DESTDIR) "$$run"; \
		else \
			env -u REDOXER_SYSROOT redoxer exec --folder "$(DESTDIR)/:/" $$d-selftest; \
		fi; \
	done

test-virtio-fs: all
	$(MAKE) install
	$(MAKE) selftests
	cp -v "$(TARGET_DIR)/virtio-fsd-selftest" "$(DESTDIR)/usr/bin"
	REDOXER_SYSROOT=$(DESTDIR) $(SRC_DIR)/selftests/virtio-fsd/scripts/redoxer-run.sh

# test with interactive gui
test-gui: all
	$(MAKE) install
	REDOXER_SYSROOT=$(DESTDIR) redoxer exec --gui ion

# test the ipcd examples
test-ipcd: all
	$(MAKE) install
	$(CARGO) build --target $(TARGET) -p ipcd --examples --target-dir $(BUILD_DIR)/ipcd
	REDOXER_SYSROOT=$(DESTDIR) redoxer exec --folder $(SRC_DIR)/ipcd:/root --folder $(BUILD_DIR)/ipcd/$(TARGET)/debug:/root/target -- sh -- ipcd/redoxer.sh event main unnamed shm_demo
	# FIXME: shm is currently broken

clippy:
	redoxer clippy
	cd bootstrap && redoxer clippy

# -----------------------------------------------------------------------------
# base
# -----------------------------------------------------------------------------
$(SYSROOT)/bin/redoxfs:
	REDOXER_SYSROOT=$(SYSROOT) redoxer pkg redoxfs

base:
	@mkdir -pv "$(BUILD_DIR)"
# Build daemons and drivers
	CARGO_PROFILE_RELEASE_OPT_LEVEL=s CARGO_PROFILE_RELEASE_PANIC=abort \
		$(CARGO) build $(BUILD_FLAGS) \
		--manifest-path "$(SRC_DIR)/Cargo.toml" \
		$(BASE_CARGO_ARGS) $(DRIVERS_CARGO_ARGS)
# Build initfs daemons and drivers
# FIXME fix whatever issue (feature unification?) causes most logs to be omitted
# if this is merged with the above build command.
	CARGO_PROFILE_RELEASE_OPT_LEVEL=s CARGO_PROFILE_RELEASE_PANIC=abort \
		$(CARGO) build $(BUILD_FLAGS) \
		--manifest-path "$(SRC_DIR)/Cargo.toml" \
		$(INITFS_CARGO_ARGS) $(INITFS_DRIVERS_CARGO_ARGS)
# Build crates outside the workspace
	@for bin in $(STANDALONE_BINS); do \
		$(STANDALONE_FLAGS_KEY)="$${$(STANDALONE_FLAGS_KEY):-} --cfg getrandom_backend=\"custom\"" \
		CARGO_PROFILE_RELEASE_OPT_LEVEL=s CARGO_PROFILE_RELEASE_PANIC=abort \
		$(CARGO) build $(BUILD_FLAGS) \
		--manifest-path "$(SRC_DIR)/$$bin/Cargo.toml" || exit 1; \
	done
# Build bootstrap
	cd "$(SRC_DIR)/bootstrap" && RUSTFLAGS= $(CARGO) rustc $(BUILD_FLAGS) \
		-- -Ctarget-feature=+crt-static -Clinker="$(LINKER)"

# Not part of the image. CI runs these under redoxer. the virtio-fsd-selftest
# package is the opt-in build for a live system.
selftests:
	@mkdir -pv "$(BUILD_DIR)"
		$(CARGO) build $(BUILD_FLAGS) \
		--manifest-path "$(SRC_DIR)/Cargo.toml" \
		$(TEST_CARGO_ARGS)

install-base: base $(SYSROOT)/bin/redoxfs
	@mkdir -pv "$(DESTDIR)/usr/bin" "$(DESTDIR)/usr/lib/drivers"
# Distribute binaries
	@for bin in $(BASE_BINS); do \
		cp -v "$(TARGET_DIR)/$$bin" "$(DESTDIR)/usr/bin"; \
	done
	@for bin in $(DRIVERS_BINS); do \
		cp -v "$(TARGET_DIR)/$$bin" "$(DESTDIR)/usr/lib/drivers"; \
	done
# usbctl's package also builds lsusb, pcid's lspci, netstack's ip and
# netstat (also ss)
	cp -v "$(TARGET_DIR)/lsusb" "$(TARGET_DIR)/lspci" "$(TARGET_DIR)/ip" "$(TARGET_DIR)/netstat" "$(DESTDIR)/usr/bin"
	ln -sf netstat "$(DESTDIR)/usr/bin/ss"
# mountd is also the mount, umount and lsblk commands (by program name)
	ln -sf mountd "$(DESTDIR)/usr/bin/mount"
	ln -sf mountd "$(DESTDIR)/usr/bin/umount"
	ln -sf mountd "$(DESTDIR)/usr/bin/lsblk"
# Copy configurations
	@mkdir -pv "$(DESTDIR)/usr/lib/init.d/" "$(DESTDIR)/usr/lib/pcid.d/" "$(DESTDIR)/usr/lib/xhcid.d/"
	@cp -v "$(SRC_DIR)/init.d"/* "$(DESTDIR)/usr/lib/init.d/"
	@find "$(SRC_DIR)/drivers" -maxdepth 3 -type f -name 'config.toml' | while read -r conf; do \
		driver=$$(basename "$$(dirname "$$conf")"); \
		cp -v "$$conf" "$(DESTDIR)/usr/lib/pcid.d/$$driver.toml"; \
	done
ifneq (,$(filter ohcid,$(DRIVERS_BINS)))
	@cp -v "$(SRC_DIR)/drivers/usb/ohcid/pci.toml" "$(DESTDIR)/usr/lib/pcid.d/ohcid.toml"
endif
	@cp -v "$(SRC_DIR)/drivers/usb/xhcid/drivers.toml" "$(DESTDIR)/usr/lib/xhcid.d/"

	rm -rf "$(BUILD_DIR)/initfs"
# Distribute initfs binaries
	@mkdir -pv "$(BUILD_DIR)/initfs/bin" "$(BUILD_DIR)/initfs/lib/drivers"
	for bin in $(INITFS_BINS); do \
		cp -v "$(TARGET_DIR)/$$bin" "$(BUILD_DIR)/initfs/bin"; \
	done
	for bin in $(INITFS_DRIVERS_BINS); do \
		cp -v "$(TARGET_DIR)/$$bin" "$(BUILD_DIR)/initfs/lib/drivers"; \
	done
# Strip them, as the cookbook strips the rootfs binaries: a third of the
# initfs, which the bootloader reads through the firmware (redoxfs comes
# stripped from its recipe).
	"$(STRIP)" "$(BUILD_DIR)"/initfs/bin/* "$(BUILD_DIR)"/initfs/lib/drivers/*
	cp "$(SYSROOT)/bin/redoxfs" "$(BUILD_DIR)/initfs/bin"
# Copy initfs config files
	@mkdir -p "$(BUILD_DIR)/initfs/lib/init.d" "$(BUILD_DIR)/initfs/lib/pcid.d"
	cp "$(SRC_DIR)/init.initfs.d"/* "$(BUILD_DIR)/initfs/lib/init.d/"
	cp "$(SRC_DIR)/drivers/initfs.toml" "$(BUILD_DIR)/initfs/lib/pcid.d/initfs.toml"
# Build initfs
	$(CARGO_HOST) run --manifest-path "$(SRC_DIR)/initfs/tools/Cargo.toml" --bin redox-initfs-ar -- \
		"$(BUILD_DIR)/initfs" "$(TARGET_DIR)/bootstrap" -o "$(BUILD_DIR)/initfs.img"
# Distribute initfs
	@mkdir -pv "$(DESTDIR)/usr/lib/boot"
	cp -v "$(BUILD_DIR)/initfs.img" "$(DESTDIR)/usr/lib/boot/initfs"

# Device file symlinks
	@mkdir -pv "$(DESTDIR)/dev"
	ln -sf /scheme/null $(DESTDIR)/dev/null
	ln -sf /scheme/pty/ptmx $(DESTDIR)/dev/ptmx
	ln -sf /scheme/rand $(DESTDIR)/dev/random
	ln -sf /scheme/rand $(DESTDIR)/dev/urandom
	ln -sf /scheme/zero $(DESTDIR)/dev/zero
	ln -sf /scheme/libc/tty $(DESTDIR)/dev/tty
	ln -sf /scheme/libc/stdin $(DESTDIR)/dev/stdin
	ln -sf /scheme/libc/stdout $(DESTDIR)/dev/stdout
	ln -sf /scheme/libc/stderr $(DESTDIR)/dev/stderr
	ln -sf /scheme/libc/fd $(DESTDIR)/dev/fd
	ln -sf /scheme/debug $(DESTDIR)/dev/console
