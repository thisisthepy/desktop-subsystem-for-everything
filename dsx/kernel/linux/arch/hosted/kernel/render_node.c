// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
/*
 * A render node (/dev/dri/renderD128) where a program of the host draws for the guest.
 *
 * Programs that draw look for one before they look for a driver: Mesa's EGL takes a GPU for there
 * only when the compositor names its node. The drawing itself goes over a connection to the host
 * (/dev/host-graphics). What the node makes are names for the pictures drawn there
 * (asm/hosted_picture.h), and no memory. A host without such a program gives the guest no node.
 */

#include <linux/dma-buf.h>
#include <linux/err.h>
#include <linux/fcntl.h>
#include <linux/init.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/random.h>
#include <linux/slab.h>
#include <linux/string.h>

#include <drm/drm_drv.h>
#include <drm/drm_file.h>
#include <drm/drm_ioctl.h>

#include <asm/host.h>
#include <asm/hosted_picture.h>

/* What the guest calls the host's program that draws. */
#define DRAWS "graphics"

struct picture {
	u8 key[sizeof_field(struct hosted_picture, key)];
};

static struct sg_table *picture_map(struct dma_buf_attachment *attachment,
				    enum dma_data_direction direction)
{
	return ERR_PTR(-EOPNOTSUPP);
}

static void picture_unmap(struct dma_buf_attachment *attachment, struct sg_table *table,
			  enum dma_data_direction direction)
{
}

static void picture_release(struct dma_buf *buffer)
{
	kfree(buffer->priv);
}

static const struct dma_buf_ops picture_ops = {
	.map_dma_buf	= picture_map,
	.unmap_dma_buf	= picture_unmap,
	.release	= picture_release,
};

static int picture_make(struct drm_device *node, void *data, struct drm_file *file)
{
	DEFINE_DMA_BUF_EXPORT_INFO(about);
	struct hosted_picture *asked = data;
	struct picture *picture;
	struct dma_buf *buffer;

	if (asked->flags || !asked->size || asked->size > MAX_LFS_FILESIZE)
		return -EINVAL;
	picture = kmalloc(sizeof(*picture), GFP_KERNEL_ACCOUNT);
	if (!picture)
		return -ENOMEM;
	get_random_bytes(picture->key, sizeof(picture->key));
	/* Read before the buffer has a descriptor, by which another thread could close it. */
	memcpy(asked->key, picture->key, sizeof(asked->key));

	about.ops = &picture_ops;
	about.size = asked->size;
	about.flags = O_RDWR;
	about.priv = picture;
	buffer = dma_buf_export(&about);
	if (IS_ERR(buffer)) {
		kfree(picture);
		return PTR_ERR(buffer);
	}
	asked->fd = dma_buf_fd(buffer, O_CLOEXEC);
	if (asked->fd < 0) {
		dma_buf_put(buffer);
		return asked->fd;
	}
	return 0;
}

static int picture_look(struct drm_device *node, void *data, struct drm_file *file)
{
	struct hosted_picture *asked = data;
	struct dma_buf *buffer;
	int error = -EINVAL;

	if (asked->flags)
		return -EINVAL;
	buffer = dma_buf_get(asked->fd);
	if (IS_ERR(buffer))
		return PTR_ERR(buffer);
	if (buffer->ops == &picture_ops) {
		const struct picture *picture = buffer->priv;

		asked->size = buffer->size;
		memcpy(asked->key, picture->key, sizeof(asked->key));
		error = 0;
	}
	dma_buf_put(buffer);
	return error;
}

static const struct drm_ioctl_desc node_ioctls[] = {
	DRM_IOCTL_DEF_DRV(HOSTED_PICTURE_MAKE, picture_make, DRM_RENDER_ALLOW),
	DRM_IOCTL_DEF_DRV(HOSTED_PICTURE_LOOK, picture_look, DRM_RENDER_ALLOW),
};

static const struct file_operations node_fops = {
	.owner		= THIS_MODULE,
	.open		= drm_open,
	.release	= drm_release,
	.unlocked_ioctl	= drm_ioctl,
	.compat_ioctl	= drm_compat_ioctl,
	.poll		= drm_poll,
	.read		= drm_read,
	.llseek		= noop_llseek,
	.fop_flags	= FOP_UNSIGNED_OFFSET,
};

/*
 * The kernel answers what any node is asked about buffers by the table of each open, which only a
 * driver with DRIVER_GEM has. That table stays empty.
 */
static const struct drm_driver node_driver = {
	.driver_features	= DRIVER_GEM | DRIVER_RENDER,
	.fops			= &node_fops,
	.ioctls			= node_ioctls,
	.num_ioctls		= ARRAY_SIZE(node_ioctls),
	.name			= "host_graphics",
	.desc			= "Graphics of the host",
	.major			= 1,
};

static bool __init host_draws(void)
{
	char name[64];
	unsigned long index, length;

	for (index = 0; (length = hosted_host->link_name(index, name, sizeof(name))); index++) {
		if (length == strlen(DRAWS) && !memcmp(name, DRAWS, length))
			return true;
	}
	return false;
}

static int __init node_init(void)
{
	struct platform_device *device;
	struct drm_device *node;
	int error;

	if (!host_draws())
		return 0;
	/* Libraries that list the GPUs know a device by the bus it is on. */
	device = platform_device_register_simple("host_graphics", PLATFORM_DEVID_NONE, NULL, 0);
	if (IS_ERR(device))
		return PTR_ERR(device);
	node = drm_dev_alloc(&node_driver, &device->dev);
	if (IS_ERR(node)) {
		error = PTR_ERR(node);
		goto no_node;
	}
	error = drm_dev_register(node, 0);
	if (!error)
		return 0;
	drm_dev_put(node);
no_node:
	platform_device_unregister(device);
	return error;
}
late_initcall(node_init);
