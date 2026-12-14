# SPDX-License-Identifier: GPL-2.0-or-later
#
# Out-of-tree Kbuild Makefile for qcom_qseecom_mobile.ko (/dev/qseecom_mobile)
#
# Usage (native):
#   make
#
# Usage (cross-compiling for ARM64):
#   make KDIR=/path/to/kernel-tree ARCH=arm64 CROSS_COMPILE=aarch64-linux-gnu-
#
# Copyright (C) 2026 Nitescu Ion Laurentiu <contact@nyl.ro>

obj-m += qcom_qseecom_mobile.o
ccflags-y += -I$(src)/include

KDIR ?= /lib/modules/$(shell uname -r)/build

all modules:
	$(MAKE) -C $(KDIR) M=$(CURDIR) modules

clean:
	$(MAKE) -C $(KDIR) M=$(CURDIR) clean
