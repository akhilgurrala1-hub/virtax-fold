#include <linux/highmem.h>

#include "virtax.h"

static struct page *virtax_zero;

struct page *virtax_page_new(void)
{
	return alloc_page(GFP_HIGHUSER | __GFP_ZERO);
}

void virtax_page_copy(struct page *to, struct page *from)
{
	copy_highpage(to, from);
}

void virtax_page_put(struct page *page)
{
	put_page(page);
}

void virtax_page_get(struct page *page)
{
	get_page(page);
}

/*
 * A folded page is one that several stores may have: its `private` is
 * VIRTAX_FOLDED plus the number of entries that have it. Any other page of
 * the module has 0 there. A folded page's bytes never change: every mapping
 * of it is read only, and a write takes a copy, though one store alone has it.
 * The mark is never taken off, not even with the last entry: a page being put
 * away may come back to several stores at once.
 */
#define VIRTAX_FOLDED (1L << 40)

static atomic_long_t *virtax_sharers(struct page *page)
{
	BUILD_BUG_ON(sizeof(page->private) != sizeof(atomic_long_t));
	return (atomic_long_t *)&page->private;
}

bool virtax_page_folded(struct page *page)
{
	return atomic_long_read(virtax_sharers(page)) != 0;
}

/*
 * Whether nothing but the store that has the page refers to it: no mapping,
 * no read in flight, no device still writing into it (get_user_pages). Asked
 * once the page is unmapped, under every bucket lock a fault could map it
 * again under.
 */
bool virtax_page_alone(struct page *page)
{
	return page_count(page) == 1 && !folio_mapped(page_folio(page));
}

bool virtax_page_seal(struct page *page)
{
	if (!virtax_page_alone(page))
		return false;
	atomic_long_set(virtax_sharers(page), VIRTAX_FOLDED + 1);
	return true;
}

/* One more store has the page: whether it is the first, so that its memory is to be counted. */
bool virtax_page_shared(struct page *page)
{
	long was = atomic_long_fetch_add_unless(virtax_sharers(page), 1, 0);

	return was == 0 || was == VIRTAX_FOLDED;
}

/* One store fewer has the page: whether that was the last, or its only one. */
bool virtax_page_unshared(struct page *page)
{
	return !virtax_page_folded(page) || atomic_long_dec_return(virtax_sharers(page)) == VIRTAX_FOLDED;
}

bool virtax_page_same(struct page *a, struct page *b)
{
	void *left = kmap_local_page(a);
	void *right = kmap_local_page(b);
	bool same = !memcmp(left, right, PAGE_SIZE);

	kunmap_local(right);
	kunmap_local(left);
	return same;
}

bool virtax_page_mapped(struct page *page)
{
	return folio_mapped(page_folio(page));
}

struct page *virtax_zero_page(void)
{
	return virtax_zero;
}

#if VIRTAX_CAN_INSERT
vm_fault_t virtax_insert(struct vm_fault *vmf, struct page *page, bool write)
{
	return vmf_insert_page_mkwrite(vmf, page, write);
}
#else
vm_fault_t virtax_insert(struct vm_fault *vmf, struct page *page, bool write)
{
	return VM_FAULT_SIGBUS;
}
#endif

int virtax_page_from_user(struct page *page, u64 from)
{
	void *address = kmap_local_page(page);
	unsigned long left = copy_from_user(address, (const void __user *)(uintptr_t)from, PAGE_SIZE);

	kunmap_local(address);
	return left ? -EFAULT : 0;
}

int virtax_page_to_user(u64 to, struct page *page)
{
	void *address = kmap_local_page(page);
	unsigned long left = copy_to_user((void __user *)(uintptr_t)to, address, PAGE_SIZE);

	kunmap_local(address);
	return left ? -EFAULT : 0;
}

bool virtax_page_is_zero(struct page *page)
{
	void *address = kmap_local_page(page);
	bool zero = *(const u64 *)address == 0 && !memchr_inv(address, 0, PAGE_SIZE);

	kunmap_local(address);
	return zero;
}

void virtax_resched(void)
{
	cond_resched();
}

bool virtax_insert_near(struct vm_fault *vmf, long offset, struct page *page)
{
	unsigned long address = vmf->address + offset * (long)PAGE_SIZE;

	return vm_insert_page(vmf->vma, address, page) == 0;
}

int virtax_pages_init(void)
{
	virtax_zero = virtax_page_new();
	return virtax_zero ? 0 : -ENOMEM;
}

void virtax_pages_exit(void)
{
	__free_page(virtax_zero);
}
