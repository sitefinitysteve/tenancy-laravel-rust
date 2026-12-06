import { Form, Head, Link } from '@inertiajs/react';
import { Database, Download, FileSpreadsheet, FolderKanban, Trash2, Users } from 'lucide-react';
import InputError from '@/components/input-error';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import type { Member, Project, Tenant } from '@/types';

type Props = {
    tenant: Tenant;
    database: string;
    projects: Project[];
    members: Member[];
    export: string | null;
};

export default function Dashboard({ tenant, database, projects, members, export: exportPath }: Props) {
    return (
        <>
            <Head title={`${tenant.name} dashboard`} />
            <div className="flex h-full flex-1 flex-col gap-4 overflow-x-auto rounded-xl p-4">
                <div className="grid auto-rows-min gap-4 md:grid-cols-2 xl:grid-cols-4">
                    <Stat label="Tenant" value={tenant.name}>
                        <span className="font-mono">/{tenant.slug}</span>
                        {tenant.creator && <> · created by {tenant.creator.name}</>}
                    </Stat>
                    <Stat label="Database this page read" value={database} icon={<Database className="size-4" />}>
                        From <span className="font-mono">current_database()</span>, asked inside the request
                    </Stat>
                    <Stat label="Projects" value={String(projects.length)} icon={<FolderKanban className="size-4" />}>
                        Only {tenant.name}'s. Switch tenants in the sidebar to compare.
                    </Stat>
                    <Stat label="Members" value={String(members.length)} icon={<Users className="size-4" />}>
                        Copies of central users, kept in {tenant.name}'s database
                    </Stat>
                </div>

                <div className="flex flex-1 flex-col gap-6 rounded-xl border border-sidebar-border/70 p-6 dark:border-sidebar-border">
                    <div>
                        <h2 className="text-base font-semibold">{tenant.name}'s projects</h2>
                        <p className="text-sm text-muted-foreground">
                            A project you add here is written to <span className="font-mono">{database}</span>, and no
                            other tenant can see it.
                        </p>
                    </div>

                    <Form
                        action={`/${tenant.slug}/projects`}
                        method="post"
                        resetOnSuccess
                        options={{ preserveScroll: true }}
                        className="flex flex-col gap-2 sm:max-w-md"
                    >
                        {({ errors, processing }) => (
                            <>
                                <Label htmlFor="name">New project</Label>
                                <div className="flex gap-2">
                                    <Input id="name" name="name" placeholder="Project name" required />
                                    <Button disabled={processing}>Add</Button>
                                </div>
                                <InputError message={errors.name} />
                            </>
                        )}
                    </Form>

                    {projects.length === 0 ? (
                        <p className="text-sm text-muted-foreground">No projects yet.</p>
                    ) : (
                        <ul className="divide-y rounded-lg border">
                            {projects.map((project) => (
                                <li key={project.id} className="flex items-center justify-between gap-4 px-4 py-3">
                                    <div className="min-w-0">
                                        <p className="truncate text-sm font-medium">{project.name}</p>
                                        <p className="text-xs text-muted-foreground">
                                            #{project.id} in {database}
                                            {project.member && <> · added by {project.member.name}</>}
                                        </p>
                                    </div>
                                    <Button variant="ghost" size="icon" asChild>
                                        <Link
                                            href={`/${tenant.slug}/projects/${project.id}`}
                                            method="delete"
                                            as="button"
                                            preserveScroll
                                            aria-label={`Delete ${project.name}`}
                                        >
                                            <Trash2 className="size-4" />
                                        </Link>
                                    </Button>
                                </li>
                            ))}
                        </ul>
                    )}

                    <div className="flex flex-wrap items-center gap-2 border-t pt-4">
                        <Button variant="outline" size="sm" asChild>
                            <Link href={`/${tenant.slug}/exports`} method="post" as="button" preserveScroll>
                                <FileSpreadsheet className="size-4" />
                                Export to CSV
                            </Link>
                        </Button>
                        {exportPath && (
                            <Button variant="ghost" size="sm" asChild>
                                <a href={`/${tenant.slug}/exports/projects.csv`}>
                                    <Download className="size-4" />
                                    Download the last export
                                </a>
                            </Button>
                        )}
                        <p className="text-xs text-muted-foreground">
                            A queued job writes it as {tenant.name}, to{' '}
                            <span className="font-mono">
                                {exportPath ?? `tenants/${tenant.slug}/exports/projects.csv`}
                            </span>
                        </p>
                    </div>
                </div>

                <div className="flex flex-col gap-4 rounded-xl border border-sidebar-border/70 p-6 dark:border-sidebar-border">
                    <div>
                        <h2 className="text-base font-semibold">{tenant.name}'s team</h2>
                        <p className="text-sm text-muted-foreground">
                            Names and emails are copied from the central users and follow their changes. Roles are{' '}
                            {tenant.name}'s own.
                        </p>
                    </div>
                    <ul className="divide-y rounded-lg border">
                        {members.map((member) => (
                            <li key={member.id} className="flex items-center justify-between gap-4 px-4 py-3">
                                <div className="min-w-0">
                                    <p className="truncate text-sm font-medium">{member.name}</p>
                                    <p className="truncate text-xs text-muted-foreground">{member.email}</p>
                                </div>
                                <span className="rounded-md border px-2 py-0.5 text-xs text-muted-foreground">
                                    {member.role}
                                </span>
                            </li>
                        ))}
                    </ul>
                </div>
            </div>
        </>
    );
}

function Stat({
    label,
    value,
    icon,
    children,
}: {
    label: string;
    value: string;
    icon?: React.ReactNode;
    children: React.ReactNode;
}) {
    return (
        <div className="flex flex-col gap-1 rounded-xl border border-sidebar-border/70 p-4 dark:border-sidebar-border">
            <div className="flex items-center gap-2 text-sm text-muted-foreground">
                {icon}
                {label}
            </div>
            <p className="truncate font-mono text-2xl font-semibold">{value}</p>
            <p className="text-xs text-muted-foreground">{children}</p>
        </div>
    );
}

Dashboard.layout = {
    breadcrumbs: [
        {
            title: 'Dashboard',
            href: '/dashboard',
        },
    ],
};
