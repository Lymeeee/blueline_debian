obj-m += cs40l20_blueline.o
cs40l20_blueline-y := cs40l2x_core.o cs40l2x-tables.o
ccflags-y += -I$(src)/include

KDIR ?= /lib/modules/$(shell uname -r)/build

all modules:
	$(MAKE) -C $(KDIR) M=$(CURDIR) modules

clean:
	$(MAKE) -C $(KDIR) M=$(CURDIR) clean
