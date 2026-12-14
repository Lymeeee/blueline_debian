/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Minimal mainline I2C power_supply driver for IDT/Renesas P9221-R Qi Wireless
 * Power Receiver on Google Pixel 3 (blueline).
 */

#include <linux/delay.h>
#include <linux/gpio/consumer.h>
#include <linux/i2c.h>
#include <linux/interrupt.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/power_supply.h>
#include <linux/regmap.h>

#define P9221_CHIP_ID_REG		0x00
#define P9221_CHIP_ID			0x9220
#define P9221_CHIP_REV_REG		0x02
#define P9221_STATUS_REG		0x34
#define P9221_INT_REG			0x36
#define P9221_INT_ENABLE_REG		0x38
#define P9221R5_INT_CLEAR_REG		0x3A
#define P9221R5_VOUT_SET_REG		0x3C
#define P9221R5_ILIM_SET_REG		0x3D
#define P9221R5_VRECT_REG		0x40
#define P9221R5_VOUT_REG		0x42
#define P9221R5_IOUT_REG		0x44
#define P9221R5_OP_FREQ_REG		0x48
#define P9221R5_SYSTEM_MODE_REG		0x4C
#define P9221R5_SYSTEM_MODE_EXTENDED	BIT(3)

struct p9221_dev {
	struct i2c_client *client;
	struct regmap *regmap;
	struct power_supply *psy;
	struct gpio_desc *det_gpio;
	struct gpio_desc *qien_gpio;
	struct gpio_desc *slct_gpio;
};

static const struct regmap_config p9221_regmap_config = {
	.reg_bits = 16,
	.val_bits = 8,
	.reg_format_endian = REGMAP_ENDIAN_BIG,
	.max_register = 0x1FF,
};

static int p9221_read16(struct p9221_dev *p, unsigned int reg, u16 *val)
{
	u8 buf[2];
	int ret;

	ret = regmap_bulk_read(p->regmap, reg, buf, 2);
	if (ret)
		return ret;
	*val = (u16)buf[0] | ((u16)buf[1] << 8);
	return 0;
}

static bool p9221_is_online(struct p9221_dev *p)
{
	u16 chip_id = 0;

	if (p->det_gpio && gpiod_get_value_cansleep(p->det_gpio) > 0)
		return true;
	return p9221_read16(p, P9221_CHIP_ID_REG, &chip_id) == 0 &&
	       chip_id == P9221_CHIP_ID;
}

static enum power_supply_property p9221_props[] = {
	POWER_SUPPLY_PROP_ONLINE,
	POWER_SUPPLY_PROP_PRESENT,
	POWER_SUPPLY_PROP_STATUS,
	POWER_SUPPLY_PROP_VOLTAGE_NOW,
	POWER_SUPPLY_PROP_CURRENT_NOW,
	POWER_SUPPLY_PROP_VOLTAGE_MAX,
	POWER_SUPPLY_PROP_MODEL_NAME,
	POWER_SUPPLY_PROP_MANUFACTURER,
};

static int p9221_get_property(struct power_supply *psy,
			      enum power_supply_property psp,
			      union power_supply_propval *val)
{
	struct p9221_dev *p = power_supply_get_drvdata(psy);
	bool online = p9221_is_online(p);
	u16 raw16 = 0;
	unsigned int mode = 0;

	switch (psp) {
	case POWER_SUPPLY_PROP_MANUFACTURER:
		val->strval = "IDT/Renesas";
		return 0;
	case POWER_SUPPLY_PROP_MODEL_NAME:
		val->strval = "P9221-R Wireless Charger";
		return 0;
	case POWER_SUPPLY_PROP_ONLINE:
	case POWER_SUPPLY_PROP_PRESENT:
		val->intval = online ? 1 : 0;
		return 0;
	case POWER_SUPPLY_PROP_STATUS:
		val->intval = online ? POWER_SUPPLY_STATUS_CHARGING :
				       POWER_SUPPLY_STATUS_DISCHARGING;
		return 0;
	case POWER_SUPPLY_PROP_VOLTAGE_NOW:
		if (!online || p9221_read16(p, P9221R5_VOUT_REG, &raw16))
			val->intval = 0;
		else
			val->intval = (int)raw16 * 1000; /* mV -> uV */
		return 0;
	case POWER_SUPPLY_PROP_CURRENT_NOW:
		if (!online || p9221_read16(p, P9221R5_IOUT_REG, &raw16))
			val->intval = 0;
		else
			val->intval = (int)raw16 * 1000; /* mA -> uA */
		return 0;
	case POWER_SUPPLY_PROP_VOLTAGE_MAX:
		if (online && !regmap_read(p->regmap, P9221R5_SYSTEM_MODE_REG, &mode) &&
		    (mode & P9221R5_SYSTEM_MODE_EXTENDED))
			val->intval = 9000000; /* Qi EPP 9V */
		else
			val->intval = 5000000; /* Qi BPP 5V */
		return 0;
	default:
		return -EINVAL;
	}
}

static irqreturn_t p9221_irq_handler(int irq, void *data)
{
	struct p9221_dev *p = data;

	power_supply_changed(p->psy);
	return IRQ_HANDLED;
}

static const struct power_supply_desc p9221_psy_desc = {
	.name = "wireless",
	.type = POWER_SUPPLY_TYPE_WIRELESS,
	.properties = p9221_props,
	.num_properties = ARRAY_SIZE(p9221_props),
	.get_property = p9221_get_property,
};

static int p9221_probe(struct i2c_client *client)
{
	struct power_supply_config psy_cfg = {};
	struct p9221_dev *p;
	u16 chip_id = 0;
	int ret;

	p = devm_kzalloc(&client->dev, sizeof(*p), GFP_KERNEL);
	if (!p)
		return -ENOMEM;

	p->client = client;
	i2c_set_clientdata(client, p);

	p->regmap = devm_regmap_init_i2c(client, &p9221_regmap_config);
	if (IS_ERR(p->regmap))
		return PTR_ERR(p->regmap);

	p->det_gpio = devm_gpiod_get_optional(&client->dev, "idt,det", GPIOD_IN);
	if (IS_ERR(p->det_gpio))
		p->det_gpio = NULL;

	/* QIEN active-low: assert 1 (logical active = low) to enable wireless RX */
	p->qien_gpio = devm_gpiod_get_optional(&client->dev, "idt,qien", GPIOD_OUT_HIGH);
	if (IS_ERR(p->qien_gpio))
		p->qien_gpio = NULL;

	p->slct_gpio = devm_gpiod_get_optional(&client->dev, "idt,slct", GPIOD_OUT_LOW);
	if (IS_ERR(p->slct_gpio))
		p->slct_gpio = NULL;

	psy_cfg.drv_data = p;
	psy_cfg.fwnode = dev_fwnode(&client->dev);

	p->psy = devm_power_supply_register(&client->dev, &p9221_psy_desc, &psy_cfg);
	if (IS_ERR(p->psy))
		return PTR_ERR(p->psy);

	if (client->irq > 0) {
		ret = devm_request_threaded_irq(&client->dev, client->irq, NULL,
						p9221_irq_handler,
						IRQF_TRIGGER_LOW | IRQF_ONESHOT,
						"p9221-irq", p);
		if (ret)
			dev_warn(&client->dev, "failed to request irq %d: %d\n", client->irq, ret);
	}

	if (p9221_read16(p, P9221_CHIP_ID_REG, &chip_id) == 0)
		dev_info(&client->dev, "P9221 wireless charger online (chip_id=0x%04x)\n", chip_id);
	else
		dev_info(&client->dev, "P9221 wireless charger registered (standby until placed on pad)\n");

	return 0;
}

static const struct of_device_id p9221_of_match[] = {
	{ .compatible = "idt,p9221" },
	{ }
};
MODULE_DEVICE_TABLE(of, p9221_of_match);

static struct i2c_driver p9221_driver = {
	.driver = {
		.name = "p9221-blueline",
		.of_match_table = p9221_of_match,
	},
	.probe = p9221_probe,
};
module_i2c_driver(p9221_driver);

MODULE_DESCRIPTION("IDT/Renesas P9221-R Wireless Charger driver for Pixel 3");
MODULE_LICENSE("GPL");
