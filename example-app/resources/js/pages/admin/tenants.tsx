import { Form, Head } from '@inertiajs/react';
import Heading from '@/components/heading';
import { Button } from '@/components/ui/button';
import type { Member, Tenant } from '@/types';

type Props = {
    directory: { tenant: Tenant; members: Member[] }[];
};

export default function AdminTenants({ directory }: Props) {
    return (
        <>
            <Head title="Support" />
            <div className="flex flex-col gap-6 p-4">
                <Heading
                    title="Support"
                    description="Sign in as a tenant's member to see what they see. Each link is a single-use token that only that tenant accepts."
                />

                {directory.map(({ tenant, members }) => (
                    <section
                        key={tenant.id}
                        className="rounded-xl border border-sidebar-border/70 p-4 dark:border-sidebar-border"
                    >
                        <h2 className="text-base font-semibold">
                            {tenant.name}{' '}
                            <span className="font-mono text-sm text-muted-foreground">/{tenant.slug}</span>
                        </h2>
                        <ul className="mt-3 divide-y rounded-lg border">
                            {members.map((member) => (
                                <li key={member.id} className="flex items-center justify-between gap-4 px-4 py-3">
                                    <div className="min-w-0">
                                        <p className="truncate text-sm font-medium">{member.name}</p>
                                        <p className="truncate text-xs text-muted-foreground">
                                            {member.email} · {member.role}
                                        </p>
                                    </div>
                                    <Form action="/admin/impersonations" method="post">
                                        <input type="hidden" name="tenant_id" value={tenant.id} />
                                        <input type="hidden" name="user_id" value={member.user_id} />
                                        <Button variant="outline" size="sm">
                                            Sign in as {member.name}
                                        </Button>
                                    </Form>
                                </li>
                            ))}
                        </ul>
                    </section>
                ))}
            </div>
        </>
    );
}

AdminTenants.layout = {
    breadcrumbs: [{ title: 'Support', href: '/admin/tenants' }],
};
